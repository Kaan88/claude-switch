use super::FocusKind;
use crate::{Refusal, Roots};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// Offer a handover when a tab with a large context is used again after its prompt cache TTL
    /// has expired (`idleOffer.enabled`, on by default).
    pub idle_offer: bool,
    /// Minimum context tokens before offering a handover after a long idle (`idleOffer.tokens`,
    /// default [`DEFAULT_IDLE_TOKENS`]).
    pub idle_tokens: u64,
    /// Where a handover continues: false (the default) is in place, in the tab that runs the
    /// session; true opens a new tab. Paired with [`Self::compact_in_place`] so older Switch
    /// builds reading `continueIn` (`"thisTab"` / `"newTab"`) still see a sane choice.
    pub new_tab: bool,
    /// When `!new_tab`, true runs `/compact` in place to keep the same session ID (and Chrome tab
    /// groups); false (the default) runs `/clear` and sends a handover note to a fresh session.
    pub compact_in_place: bool,
    /// Remove a handed-over session (to the Recycle Bin) once its successor is done (ended or
    /// itself handed over). On by default (owner, 2026-12-14).
    pub cleanup_handed_over: bool,
    /// Focus texts replacing the built-in ones, by [`FocusKind::index`]; `None` is built-in.
    pub focus: [Option<String>; 3],
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            model: String::new(),
            consents: BTreeSet::new(),
            default_agent: None,
            auto: AutoHandover::default(),
            auto_point: HardPoint::default(),
            scale_told: false,
            trigger: crate::rollover::Mode::default(),
            idle_offer: true,
            idle_tokens: DEFAULT_IDLE_TOKENS,
            new_tab: false,
            compact_in_place: false,
            cleanup_handed_over: true,
            focus: Default::default(),
        }
    }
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

/// Where a handover continues: in this tab (fresh session via `/clear` + note, or same session via
/// `/compact`) or in a new tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContinueIn {
    /// `/clear`, then the handover as the first message.
    #[default]
    FreshSession,
    /// `/compact` in place, keeping the same session ID (Chrome tab groups and background jobs).
    SameSession,
    /// Open a new tab with the handover as the first message.
    NewTab,
}

impl ContinueIn {
    pub const OPTIONS: [(Self, &'static str, &'static str); 3] = [
        (Self::FreshSession, "thisTab", "This tab, fresh session"),
        (Self::SameSession, "sameSession", "This tab, same session"),
        (Self::NewTab, "newTab", "A new tab"),
    ];

    pub fn index(self) -> usize {
        Self::OPTIONS.iter().position(|(mode, _, _)| *mode == self).unwrap_or(0)
    }

    pub fn label(self) -> &'static str {
        Self::OPTIONS[self.index()].2
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::FreshSession => "fresh session",
            Self::SameSession => "same session",
            Self::NewTab => "new tab",
        }
    }

    pub fn key(self) -> &'static str {
        Self::OPTIONS[self.index()].1
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::OPTIONS.iter().find(|(_, k, _)| *k == key).map(|(mode, _, _)| *mode)
    }

    /// Serializes a per-tab override for saved tabs (`terminal-tabs.json`).
    pub fn to_json(self) -> Value {
        Value::String(self.key().to_owned())
    }

    /// Parses a per-tab override serialized by [`Self::to_json`]; returns `None` if absent/invalid.
    pub fn from_json(value: &Value) -> Option<Self> {
        value.as_str().and_then(Self::parse)
    }
}

/// The range a set percentage may take: above it Claude Code may run out of room for the summary
/// turn. The floor is the owner's 25 % set by hand (2026-12-04): lower, a 200K model would hand
/// over at about the context a fresh session starts with, at its first turn end.
pub const AUTO_PERCENT: std::ops::RangeInclusive<u8> = 25..=95;
/// The range a set token count may take.
pub const AUTO_TOKENS: std::ops::RangeInclusive<u64> = 50_000..=1_000_000;
/// The default point: about 250k tokens (owner, 2026-12-07), whatever the window.
pub const DEFAULT_TOKENS: u64 = 250_000;
/// The range the idle-handover offer token threshold may take.
pub const IDLE_TOKENS: std::ops::RangeInclusive<u64> = 40_000..=500_000;
/// Default token threshold for offering a handover after a long idle (owner, 2026-12-14).
pub const DEFAULT_IDLE_TOKENS: u64 = 80_000;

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

    /// Serializes a single point (used for per-tab overrides in saved tabs).
    pub fn to_json(self) -> Value {
        match self {
            Self::Tokens(t) => json!({"by": "tokens", "tokens": t}),
            Self::Percent(p) => json!({"by": "percent", "percent": p}),
            Self::Claude => json!({"by": "claude"}),
        }
    }

    /// Parses a single point serialized by [`Self::to_json`]; returns `None` if absent or invalid.
    pub fn from_json(value: &Value) -> Option<Self> {
        match value["by"].as_str()? {
            "tokens" => value["tokens"].as_u64().filter(|n| AUTO_TOKENS.contains(n)).map(Self::Tokens),
            "percent" => value["percent"]
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| AUTO_PERCENT.contains(n))
                .map(Self::Percent),
            "claude" => Some(Self::Claude),
            _ => None,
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
            idle_offer: value["idleOffer"]["enabled"].as_bool().unwrap_or(true),
            idle_tokens: value["idleOffer"]["tokens"]
                .as_u64()
                .filter(|n| IDLE_TOKENS.contains(n))
                .unwrap_or(DEFAULT_IDLE_TOKENS),
            new_tab: match value["continueIn"].as_str() {
                Some("newTab") => true,
                Some(_) => false,
                None => value["new_tab"].as_bool().unwrap_or(false),
            },
            compact_in_place: match value["continueIn"].as_str() {
                Some("newTab") => false,
                Some("sameSession") => true,
                Some(_) => value["compactInPlace"].as_bool().unwrap_or(false),
                None => {
                    !value["new_tab"].as_bool().unwrap_or(false) && value["compactInPlace"].as_bool().unwrap_or(false)
                }
            },
            cleanup_handed_over: value["cleanupHandedOver"].as_bool().unwrap_or(true),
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
            "idleOffer": {"enabled": self.idle_offer, "tokens": self.idle_tokens},
            "continueIn": if self.new_tab { "newTab" } else { "thisTab" },
            "compactInPlace": self.compact_in_place && !self.new_tab,
            "cleanupHandedOver": self.cleanup_handed_over,
            "focus": FocusKind::ALL
                .iter()
                .filter_map(|kind| Some((kind.key().to_owned(), Value::from(self.focus[kind.index()].clone()?))))
                .collect::<serde_json::Map<_, _>>(),
        })
    }

    /// Effective where-it-continues choice.
    pub fn continue_in(&self) -> ContinueIn {
        if self.new_tab {
            ContinueIn::NewTab
        } else if self.compact_in_place {
            ContinueIn::SameSession
        } else {
            ContinueIn::FreshSession
        }
    }

    /// Updates both `new_tab` and `compact_in_place` from a [`ContinueIn`] choice.
    pub fn set_continue_in(&mut self, value: ContinueIn) {
        self.new_tab = value == ContinueIn::NewTab;
        self.compact_in_place = value == ContinueIn::SameSession;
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

pub(super) fn directory(roots: &Roots, create: bool) -> io::Result<PathBuf> {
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

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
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
    let mut covers = Vec::new();
    if let Some(older) = replaces {
        if kept_id(roots, older).as_deref() != Some(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Predecessor is not a kept handover of this session",
            ));
        }
        check_mark_owner(&dir, older)?;
        if let Some(mark) = read_mark(older)? {
            for name in mark.covers {
                if valid_covered(roots, &dir, id, older, &name).is_some() && !covers.contains(&name) {
                    covers.push(name);
                }
            }
        }
        if let Some(older_name) = older.file_name().and_then(|n| n.to_str()).map(str::to_owned)
            && !covers.contains(&older_name)
        {
            covers.push(older_name);
        }
        if covers.len() > MAX_COVERS {
            let excess = covers.len() - MAX_COVERS;
            covers.drain(..excess);
        }
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    for bump in 0..100 {
        let path = dir.join(format!("{id}-{:020}.md", stamp + bump));
        match fs::symlink_metadata(&path) {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(self_name) = path.file_name().and_then(|n| n.to_str()) {
            covers.retain(|name| name != self_name);
        }
        // Publish the mark first. A crash can leave a mark without a file, never a
        // completed handover invisible to recovery. The orphan sweep shares this lock.
        if unopened {
            write_mark(&path, &covers)?;
        }
        crate::util::write_new_private(&path, text.as_bytes()).map_err(io::Error::other)?;
        crate::util::settle(&path);
        #[cfg(test)]
        if CHECK_PUBLISHED.with(|check| check.get()) {
            assert!(path.with_extension(UNOPENED).is_file(), "published handover has no recovery mark");
        }
        // Now that the new revision and its mark (listing every covered predecessor) are on disk,
        // retire the covered revisions' marks under this same lock so only the newest is offered.
        // Any failure here is safe: the new mark carries the full covered set for later settling.
        if unopened && !covers.is_empty() {
            for name in &covers {
                let covered = dir.join(name);
                if matches!(held_by_other(&dir, &covered), Ok(false)) {
                    let _ = fs::remove_file(covered.with_extension(UNOPENED));
                }
            }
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

/// Prefix for each earlier kept revision of the same review covered by a `.unopened` mark.
const COVERS_PREFIX: &str = "covers:";
/// Upper bound on covered predecessor filenames recorded in one mark.
const MAX_COVERS: usize = 100;
/// Maximum byte length read from a `.unopened` mark file.
const MARK_LIMIT: usize = 16 * 1024;

struct Mark {
    owner: Option<String>,
    covers: Vec<String>,
}

/// Validates that `name` is a plain kept handover filename belonging to `session_id` (and not
/// `self_path`), returning its path inside `dir`.
fn valid_covered(roots: &Roots, dir: &Path, session_id: &str, self_path: &Path, name: &str) -> Option<PathBuf> {
    if !Path::new(name).file_name().is_some_and(|f| f == name) {
        return None;
    }
    let candidate = dir.join(name);
    if candidate == self_path {
        return None;
    }
    (kept_id(roots, &candidate).as_deref() == Some(session_id)).then_some(candidate)
}

/// Writes the mark beside the kept handover at `path`, naming this window and any earlier
/// revisions of the same review that this mark covers.
fn write_mark(path: &Path, covers: &[String]) -> io::Result<()> {
    let name = path.parent().and_then(owner).ok_or_else(|| io::Error::other("Could not claim the handover lock"))?;
    let mut content = name;
    for covered in covers.iter().take(MAX_COVERS) {
        content.push('\n');
        content.push_str(COVERS_PREFIX);
        content.push_str(covered);
    }
    crate::util::write_recovery_file(&path.with_extension(UNOPENED), content.as_bytes()).map_err(io::Error::other)
}

/// Reads a `.unopened` mark file. `Ok(None)` when absent; an unreadable mark returns `Err`.
fn read_mark(file: &Path) -> io::Result<Option<Mark>> {
    match crate::read_bounded(&file.with_extension(UNOPENED), MARK_LIMIT) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(io::Error::other)?;
            let mut owner = None;
            let mut covers = Vec::new();
            for (i, raw) in text.lines().enumerate() {
                let line = raw.trim();
                if i == 0 && owner_name(line) {
                    owner = Some(line.to_owned());
                } else if let Some(name) = line.strip_prefix(COVERS_PREFIX) {
                    let name = name.trim();
                    if !name.is_empty() && covers.len() < MAX_COVERS && !covers.iter().any(|c| c == name) {
                        covers.push(name.to_owned());
                    }
                }
            }
            Ok(Some(Mark { owner, covers }))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// None for an absent or legacy mark. A sharing violation is not evidence that
/// the owner has gone away.
fn marked_owner(file: &Path) -> io::Result<Option<String>> {
    Ok(read_mark(file)?.and_then(|m| m.owner))
}

fn held_by_other(dir: &Path, file: &Path) -> io::Result<bool> {
    let Some(name) = marked_owner(file)? else { return Ok(false) };
    if !crate::util::lock_held(&dir.join(&name)) {
        return Ok(false);
    }
    let mine = OWNERS
        .lock()
        .map_err(|_| io::Error::other("Could not check the handover owner"))?
        .iter()
        .any(|(held, mine, _)| held == dir && mine == &name);
    Ok(!mine)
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

/// [`save_unopened`] for an edit of the kept handover at `replaces` (of the same session `id`):
/// the new mark records the full flat set of revisions covered by this review (everything
/// `replaces` covered plus `replaces` itself) and retires their marks under the same lock, so
/// only the newest revision is offered and settling it cleans up any leftover marks even after a
/// crash.
pub fn save_unopened_replacing(roots: &Roots, id: &str, text: &str, replaces: &Path) -> io::Result<PathBuf> {
    save_revision(roots, id, text, Some(replaces), true)
}

/// Marks the kept handover at `path` as not yet opened again: an in-place handover took it and
/// has not delivered it yet, or a recovered handover is being retried, so a crash or refusal
/// offers it at the next start. Preserves any earlier revisions already listed in its mark.
pub fn mark_unopened(roots: &Roots, path: &Path) -> io::Result<()> {
    let dir = directory(roots, false)?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(io::Error::other)?;
    let Some(id) = kept_id(roots, path) else {
        return Err(io::Error::other("Not a kept handover"));
    };
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || reparse(&meta) {
        return Err(io::Error::other("The saved handover is not a regular file"));
    }
    check_mark_owner(&dir, path)?;
    let covers = read_mark(path)?
        .map(|m| {
            m.covers
                .into_iter()
                .filter(|name| valid_covered(roots, &dir, &id, path, name).is_some())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    write_mark(path, &covers)
}

/// The handover at `path` was opened or kept: it is no longer offered at the next start, and any
/// earlier revisions covered by its mark are retired with it. Never waits (for the window thread).
pub fn mark_opened(roots: &Roots, path: &Path) {
    let _ = settle(roots, path, false);
}

/// The handover at `path` was opened: its mark and the marks of every same-session revision listed
/// in its `covers:` set are removed under one retention lock (waiting briefly if busy; worker
/// thread only). Entries naming another session or an unexpected file are ignored, and a file held
/// by another live window is left alone. An unreadable mark stops with the error and keeps the
/// mark.
pub fn settle_opened(roots: &Roots, path: &Path) -> io::Result<()> {
    settle(roots, path, true)
}

fn settle(roots: &Roots, path: &Path, wait: bool) -> io::Result<()> {
    let Some(id) = kept_id(roots, path) else {
        return Err(io::Error::other("Not a kept handover"));
    };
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
    let covered: Vec<PathBuf> = read_mark(path)?
        .map(|m| m.covers.into_iter().filter_map(|name| valid_covered(roots, &dir, &id, path, &name)).collect())
        .unwrap_or_default();
    let gone = |r: io::Result<()>| match r {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    // Covered marks first, the submitted mark last: an error mid-way leaves the newest as the
    // recovery candidate, never a stale older copy.
    for older in &covered {
        if older.with_extension(UNOPENED).try_exists()? && !held_by_other(&dir, older)? {
            gone(fs::remove_file(older.with_extension(UNOPENED)))?;
        }
    }
    gone(fs::remove_file(path.with_extension(UNOPENED)))
}

/// Deletes a handover saved by [`save_unopened`] and never opened (its review was discarded).
/// Only a file of this app's handover folder that is still marked unopened is deleted; any
/// earlier revisions covered by its mark have their marks retired without deleting their files.
pub fn discard_unopened(roots: &Roots, path: &Path) -> io::Result<()> {
    let marker = path.with_extension(UNOPENED);
    let Some(id) = kept_id(roots, path) else {
        return Ok(());
    };
    let dir = directory(roots, false)?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(io::Error::other)?;
    check_mark_owner(&dir, path)?;
    if !marker.try_exists()? {
        return Ok(());
    }
    if let Some(mark) = read_mark(path)? {
        for name in mark.covers {
            if let Some(older) = valid_covered(roots, &dir, &id, path, &name)
                && older.with_extension(UNOPENED).try_exists()?
                && !held_by_other(&dir, &older)?
            {
                let _ = fs::remove_file(older.with_extension(UNOPENED));
            }
        }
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

/// What the note's delivery marker tells Housekeeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverMarker {
    Unopened,
    Absent,
    Unreadable,
}

/// A saved handover note in the read-only Housekeeping inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoverNote {
    pub path: PathBuf,
    pub size: u64,
    pub marker: HandoverMarker,
}

/// Finds saved handover notes independently of transcript discovery. An absent marker can suggest
/// delivery, but `compact --save` marks nothing, and older versions did not mark what `--open` saved.
pub fn stored_notes(roots: &Roots) -> io::Result<Vec<HandoverNote>> {
    let dir = match directory(roots, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if kept_id(roots, &path).is_none() {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || reparse(&meta) {
            continue;
        }
        let marker = match fs::symlink_metadata(path.with_extension(UNOPENED)) {
            Ok(_) => HandoverMarker::Unopened,
            Err(e) if e.kind() == io::ErrorKind::NotFound => HandoverMarker::Absent,
            Err(_) => HandoverMarker::Unreadable,
        };
        found.push(HandoverNote { path, size: meta.len(), marker });
    }
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// A note this new may still be on its way to the session it opens.
const NOTE_REST: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Why the kept handover at `path` may still be needed; `None` when nothing says so. `active` says
/// whether a session runs, is open, or was handed over to one that does.
pub fn note_in_use(roots: &Roots, path: &Path, active: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let Some(id) = kept_id(roots, path) else { return Some("It is not a saved handover note.") };
    if !fs::symlink_metadata(path.with_extension(UNOPENED)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Some("It was not opened yet.");
    }
    if active(&id) {
        return Some("Its session, or the one it was handed over to, is open.");
    }
    let age = fs::symlink_metadata(path).and_then(|meta| meta.modified()).ok().and_then(|at| at.elapsed().ok());
    if age.is_none_or(|age| age < NOTE_REST) { Some("It was saved in the last 24 hours.") } else { None }
}

/// Moves a kept handover nobody needs any more to the Recycle Bin, or says why it stays.
pub fn recycle_note(
    roots: &Roots,
    path: &Path,
    active: &dyn Fn() -> Result<std::collections::HashSet<String>, String>,
    go_on: &dyn Fn() -> Result<(), String>,
    bin: &dyn crate::delete::Bin,
) -> Result<(), String> {
    let dir = directory(roots, false).map_err(|e| format!("The notes could not be read ({e})."))?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(|e| format!("The notes are in use ({e})."))?;
    let held = crate::delete::Held::open(path).map_err(|_| "It is no longer there.".to_owned())?;
    let may_go = || {
        let sessions = active()?;
        if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !reparse(&meta)) {
            return Err("It is no longer there.".into());
        }
        if let Some(why) = note_in_use(roots, path, &|id| sessions.contains(&id.to_ascii_lowercase())) {
            return Err(why.into());
        }
        go_on()
    };
    may_go()?;
    held.recycle(bin, may_go)
}

/// Publish a new Markdown file atomically; never replace any existing path.
pub fn export(path: &Path, text: &str) -> io::Result<()> {
    crate::util::write_new_atomic(path, text.as_bytes()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_offer_defaults_on_at_80k_and_round_trips() {
        let defaults = Preferences::default();
        assert!(defaults.idle_offer);
        assert_eq!(defaults.idle_tokens, DEFAULT_IDLE_TOKENS);
        assert_eq!(Preferences::read(&json!({})), defaults);

        let custom = Preferences { idle_offer: false, idle_tokens: 150_000, ..Preferences::default() };
        assert_eq!(Preferences::read(&custom.json()), custom);

        // Out-of-range token threshold falls back to default.
        let bad = Preferences::read(&json!({"idleOffer": {"enabled": true, "tokens": 5_000}}));
        assert!(bad.idle_offer);
        assert_eq!(bad.idle_tokens, DEFAULT_IDLE_TOKENS);
    }

    #[test]
    fn hard_point_json_round_trips_and_rejects_out_of_range() {
        for point in [HardPoint::Tokens(150_000), HardPoint::Tokens(400_000), HardPoint::Percent(40), HardPoint::Claude]
        {
            assert_eq!(HardPoint::from_json(&point.to_json()), Some(point));
        }
        assert_eq!(HardPoint::from_json(&json!({"by": "tokens", "tokens": 10})), None);
        assert_eq!(HardPoint::from_json(&json!({"by": "percent", "percent": 10})), None);
        assert_eq!(HardPoint::from_json(&json!({"by": "percent", "percent": 99})), None);
        assert_eq!(HardPoint::from_json(&json!({"by": "unknown"})), None);
        assert_eq!(HardPoint::from_json(&json!({})), None);
    }
}
