//! Claude Code's settings kept the same in every account that shares them.
//!
//! Each account's CLI folder has its own `settings.json`, and its `.claude.json` holds a few more
//! of the choices `/config` makes. A hard link between the files did not last: Claude Code saves
//! `settings.json` as a new file (`/model` does, for one), which breaks the link without a word.
//! So the files are copied instead, by [`sync`], before every launch and when the app starts:
//!
//! - a file (or preference) that changed in one account since the last sync goes to the others;
//! - when several changed, the master account's version wins, else the most recently written one;
//! - with nothing known about the last sync (the first run), the master's version wins.
//!
//! A file that is not valid JSON is never copied and never replaced, every replaced
//! `settings.json` is backed up first, and from `.claude.json` only the [`PREFS`] and the user-scope
//! `mcpServers` ([`MCP`]) are touched, and only when their value differs.
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value};

use crate::util::io_refusal;
#[cfg(test)]
use crate::util::read_json;
mod plan;
pub mod updater;
use crate::{Account, Config, Refusal, Roots};
pub(crate) use plan::check_master;

#[cfg(test)]
mod review_tests;

/// The choices `/config` keeps in `.claude.json` rather than `settings.json`, which every sharing
/// account gets too. Account details, counters and per-project state are never among them.
pub const PREFS: [&str; 15] = [
    "claudeInChromeDefaultEnabled",
    "autoCompactEnabled",
    "autoConnectIde",
    "autoInstallIdeExtension",
    "diffTool",
    "editorMode",
    "fileCheckpointingEnabled",
    "messageIdleNotifThresholdMs",
    "preferredNotifChannel",
    "showExpandedTodos",
    "showNotificationPreviews",
    "showTurnDuration",
    "terminalProgressBarEnabled",
    "todoFeatureEnabled",
    "verbose",
];

/// User-scope MCP servers in `.claude.json`, merged by name. Project-scope servers
/// (under `projects`) are never touched. An empty list cannot vote to delete other copies.
pub const MCP: &str = "mcpServers";

/// How many backups of replaced `settings.json` files are kept.
const BACKUPS: usize = 30;

/// Which accounts share and which one wins a tie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// The master account's slug; the first account when unset or unknown.
    pub master: String,
    /// The slugs of accounts that keep settings of their own.
    pub off: Vec<String>,
    /// The slugs of accounts kept wholly separate: no links to the first account's folders and
    /// no settings sync (chosen when the account was added, or later in Accounts).
    pub separate: Vec<String>,
}

impl Default for Share {
    fn default() -> Self {
        Share { master: "main".into(), off: Vec::new(), separate: Vec::new() }
    }
}

impl Share {
    /// Reads `settingsShare`. Keys of builds that added the linked folder to Claude Code's
    /// settings (`memoryDirs`, `memoryDirsAdded`, `memoryDirsFaults`, `memoryDirsRemoved`) are
    /// ignored, and gone at the next save.
    pub(crate) fn read(value: &Value) -> Share {
        let master = value["master"].as_str().filter(|s| !s.is_empty()).unwrap_or("main");
        let off = value["off"]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        let separate = value["separate"]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        // A separate account is never the master.
        let master = if separate.iter().any(|s| s == master) { "main" } else { master }.to_owned();
        Share { master, off, separate }
    }

    pub(crate) fn json(&self) -> Value {
        let mut v = serde_json::json!({"master": self.master, "off": self.off});
        if !self.separate.is_empty() {
            v["separate"] = serde_json::json!(self.separate);
        }
        v
    }

    /// Whether `slug` takes part. The master always does; an account kept separate never does.
    pub fn shares(&self, slug: &str) -> bool {
        !self.is_separate(slug) && (slug == self.master || !self.off.iter().any(|s| s == slug))
    }

    /// Whether `slug` is kept wholly separate: no links and no settings sync.
    pub fn is_separate(&self, slug: &str) -> bool {
        self.separate.iter().any(|s| s == slug)
    }

    /// Keeps `slug` separate (no links, no sync) or lets it share again. A separate account
    /// cannot be the master; the master falls back to the first account. "Keep own" (`off`) is
    /// left as it was.
    pub fn set_separate(&mut self, slug: &str, separate: bool) {
        self.separate.retain(|s| s != slug);
        if separate {
            self.separate.push(slug.to_owned());
            if self.master == slug {
                self.master = "main".into();
            }
        }
    }
}

/// Which of an account's files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// `settings.json`.
    Settings,
    /// The [`PREFS`] in `.claude.json`.
    Prefs,
    /// The sync's own record of the last sync (no account).
    State,
}

/// A write that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    /// The account; empty for [`Part::State`].
    pub slug: String,
    pub part: Part,
    pub why: String,
}

/// What one sync did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The account whose `settings.json` went to the others, and the slugs it went to (its own
    /// too, when its file was written with the change it had missed: see `kept`).
    pub settings: Option<(String, Vec<String>)>,
    /// An account that was behind (a sync could not write it) and changed its settings meanwhile:
    /// its change and the one it missed were joined. Named here with the settings both had
    /// changed (`permissions.allow`), where the account's newer value was kept.
    pub kept: Option<(String, Vec<String>)>,
    /// Accounts whose `settings.json` was missing or empty and got the shared settings.
    pub filled: Vec<String>,
    /// The preferences that changed, each with the accounts it was written to.
    pub prefs: Vec<(String, Vec<String>)>,
    /// Accounts whose `settings.json` could not be read (not JSON, perhaps mid-save), left alone.
    pub unreadable: Vec<String>,
    /// Accounts whose `.claude.json` could not be read as JSON, left alone.
    pub unreadable_prefs: Vec<String>,
    /// Writes that failed; the others were made.
    pub failed: Vec<Failed>,
}

impl Report {
    /// Something was written to an account.
    pub fn spread(&self) -> bool {
        self.settings.is_some() || !self.filled.is_empty() || !self.prefs.is_empty()
    }
}

fn state_file(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("settings-sync.json")
}

fn backup_dir(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("settings-backups")
}

pub(crate) const BOM: &[u8] = b"\xEF\xBB\xBF";
pub(crate) const SETTINGS_FILE_LIMIT: usize = crate::util::APP_FILE_LIMIT;
pub(crate) const PREFS_FILE_LIMIT: usize = 4 * crate::util::APP_FILE_LIMIT;

pub(crate) const CREDENTIAL_KEYS: &[&str] = &[
    "claudeAiOauth",
    "accessToken",
    "refreshToken",
    "idToken",
    "mcpOAuth",
    "oauthAccount",
    "primaryApiKey",
    "customApiKeyResponses",
];

/// True when a JSON value contains keys belonging to a credential store or account login record
/// rather than global Claude Code settings.
pub(crate) fn looks_like_credentials(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.iter().any(|(k, v)| CREDENTIAL_KEYS.contains(&k.as_str()) || looks_like_credentials(v))
        }
        Value::Array(items) => items.iter().any(looks_like_credentials),
        _ => false,
    }
}

pub(crate) fn credential_store_ids(roots: &Roots, config: &Config) -> Vec<crate::util::FileId> {
    let mut ids = Vec::new();
    let mut add = |path: PathBuf| {
        if let Some(id) = crate::util::path_file_id(&path)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    };
    add(roots.home.join(".claude").join(".credentials.json"));
    for account in &config.accounts {
        add(account.cli_dir.join(".credentials.json"));
    }
    ids
}

fn changed() -> Refusal {
    Refusal::Invalid("The settings file changed while Switch was saving it; try again.".into())
}

pub(crate) fn parse_object(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes.strip_prefix(BOM).unwrap_or(bytes)).ok().filter(Value::is_object)
}

fn replace_json(path: &Path, before: Option<&[u8]>, value: &Value) -> Result<(), Refusal> {
    let mut bytes = crate::util::json_bytes(path, value)?;
    if before.is_some_and(|b| b.starts_with(BOM)) {
        bytes.splice(0..0, BOM.iter().copied());
    }
    crate::cc_config::replace_if_same(path, before, &bytes).map_err(|e| e.unwrap_or_else(changed))
}

/// Reads a JSON file past a byte-order mark, and says whether it has one.
fn read_json_bom(path: &Path) -> Option<(Value, bool)> {
    let bytes = std::fs::read(path).ok()?;
    let value = serde_json::from_slice(bytes.strip_prefix(BOM).unwrap_or(&bytes)).ok()?;
    Some((value, bytes.starts_with(BOM)))
}

/// How deep the settings of an account that was behind are joined with the change it missed:
/// the settings themselves and the entries of one that is an object (`permissions.allow`,
/// `env.NAME`, a hook event). Anything below is one value.
const JOIN_DEPTH: usize = 2;

/// The settings of an account that was behind, with the change it missed: `held` is what it had
/// when the sync could not write it, `now` what it has, `synced` what the others got. Each side's
/// changes are kept; where both changed the same setting, the account's value, the newer edit,
/// stays, and the setting is named.
fn join_behind(held: &Value, now: &Value, synced: &Value) -> (Value, Vec<String>) {
    // three_way keeps its last argument on a conflict. Let it keep the account's newer edit.
    let merged = crate::merge::three_way(Some(held), Some(synced), Some(now), JOIN_DEPTH);
    // Object keys are user data too (an environment key or plugin name, for example).
    // Reports can be displayed or logged. Only name known settings, never arbitrary paths.
    let kept = merged
        .conflicts
        .iter()
        .map(|p| match p.as_slice() {
            [parent, child]
                if parent == "permissions"
                    && matches!(child.as_str(), "allow" | "deny" | "ask" | "defaultMode" | "additionalDirectories") =>
            {
                p.join(".")
            }
            [key, ..]
                if matches!(
                    key.as_str(),
                    "theme"
                        | "model"
                        | "effortLevel"
                        | "permissions"
                        | "env"
                        | "hooks"
                        | "enabledPlugins"
                        | "statusLine"
                ) =>
            {
                key.clone()
            }
            _ => "other setting".into(),
        })
        .collect::<std::collections::BTreeSet<_>>();
    (merged.value.unwrap_or_else(|| now.clone()), kept.into_iter().collect())
}

/// Syncs in this process take turns, and a caller that changes the master's file holds it from
/// the sync before its write to the one after ([`around_master`], `cc_config::save`), so no other
/// sync of this process runs in between.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The master's slug as the sync takes it, and the accounts that share.
fn members<'a>(config: &'a Config, share: &Share) -> (&'a str, Vec<&'a Account>) {
    let master = config.accounts.iter().find(|a| a.slug == share.master).map_or("main", |a| a.slug.as_str());
    let master = if share.is_separate(master) { "main" } else { master };
    (
        master,
        config
            .accounts
            .iter()
            .filter(|a| !share.is_separate(&a.slug) && (a.slug == master || share.shares(&a.slug)))
            .collect(),
    )
}

/// Metadata stamp of the files a launch's settings sync would read, or `None` when no sync is
/// needed (`members < 2` and no sync record). Cheap (`stat` only, never opens a file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncStamp {
    master: String,
    files: Vec<(PathBuf, Option<(u64, u128)>)>,
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || crate::util::reparse(&meta) {
        return None;
    }
    let modified =
        meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    Some((meta.len(), modified))
}

pub(crate) fn sync_stamp(roots: &Roots, config: &Config, share: &Share) -> Option<SyncStamp> {
    let state = state_file(roots);
    let (master, members) = members(config, share);
    let state_stamp = file_stamp(&state);
    if members.len() < 2 && state_stamp.is_none() {
        return None;
    }
    let mut files = Vec::with_capacity(1 + members.len() * 2);
    files.push((state, state_stamp));
    for a in members {
        let settings = a.cli_dir.join("settings.json");
        files.push((settings.clone(), file_stamp(&settings)));
        let profile = crate::accounts::claude_json(roots, a);
        files.push((profile.clone(), file_stamp(&profile)));
    }
    if files.iter().all(|(_, stamp)| stamp.is_none()) {
        return None;
    }
    Some(SyncStamp { master: master.to_owned(), files })
}

/// Brings every sharing account's settings to the same state (module docs). Errors writing one
/// account do not stop the others; the first is returned after all were tried.
pub fn sync(roots: &Roots, config: &Config, share: &Share) -> Result<Report, Refusal> {
    sync_for(roots, config, share, None)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Intent<'a> {
    Sync,
    Seed(&'a str),
    ResetSettings,
    ResetPref(&'a str),
}

pub(crate) fn sync_for(roots: &Roots, config: &Config, share: &Share, seed: Option<&str>) -> Result<Report, Refusal> {
    let _turn = turn();
    let _lock = sync_lock(roots, config, share)?;
    let mut report = Report::default();
    plan::run(roots, config, share, seed.map_or(Intent::Sync, Intent::Seed), &mut report)?;
    match report.failed.first() {
        Some(failed) => Err(Refusal::Io(failed.why.clone())),
        None => Ok(report),
    }
}

/// [`sync`], for a caller holding [`turn`]. Every failed write is in the report.
pub(crate) fn sync_in_turn(roots: &Roots, config: &Config, share: &Share) -> Report {
    sync_after(roots, config, share, Intent::Sync)
}

pub(crate) fn sync_after(roots: &Roots, config: &Config, share: &Share, intent: Intent<'_>) -> Report {
    let mut report = Report::default();
    if let Err(e) = plan::run(roots, config, share, intent, &mut report) {
        report.failed.push(Failed { slug: String::new(), part: Part::State, why: e.to_string() });
    }
    report
}

pub(crate) fn sync_lock(
    roots: &Roots,
    config: &Config,
    share: &Share,
) -> Result<(crate::util::Held, crate::util::Held), Refusal> {
    let lock = crate::util::lock_beside(&state_file(roots))?;
    let membership = crate::util::lock_beside(&roots.config_file())?;
    if let Some(saved) = crate::config::saved_config(roots)? {
        let slugs = |cfg: &Config| cfg.accounts.iter().map(|a| a.slug.as_str().to_owned()).collect::<Vec<_>>();
        if saved.settings_share != *share || slugs(&saved) != slugs(config) {
            return Err(Refusal::Invalid(
                "The sharing accounts changed in another window. Refresh before syncing.".into(),
            ));
        }
    }
    Ok((lock, membership))
}

/// Refuse an edit if the sync record could not be saved, a member was unreadable,
/// or the master's own copy did not catch up.
pub(crate) fn unsafe_to_write(config: &Config, first: &Report, master: &Account, part: Part) -> Option<String> {
    if let Some(failure) = first.failed.iter().find(|f| f.part == Part::State) {
        return Some(failure.why.clone());
    }
    let (_, members) = members(config, &config.settings_share);
    if !members.iter().any(|m| m.slug == master.slug) {
        return None;
    }
    let names = |slugs: &[String]| {
        slugs
            .iter()
            .map(|s| config.accounts.iter().find(|a| &a.slug == s).map_or(s.as_str(), |a| a.name.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let unreadable = match part {
        Part::Settings => &first.unreadable,
        Part::Prefs => &first.unreadable_prefs,
        Part::State => return None,
    };
    if !unreadable.is_empty() {
        return Some(format!(
            "the Claude Code settings of {} could not be read just now (Claude Code may have been saving them, or \
             they are not valid JSON), and a change made there could be lost",
            names(unreadable)
        ));
    }
    if let Some(failed) = first.failed.iter().find(|f| f.slug == master.slug && f.part == part) {
        return Some(format!(
            "{}'s settings could not be brought in line first ({})",
            master.name,
            failed.why.trim_end_matches('.')
        ));
    }
    None
}

/// Keeps `bytes` as a backup named after `name` (`settings.json`, `claude.json`); the newest
/// [`BACKUPS`] of each name are kept.
pub(crate) fn backup_bytes(roots: &Roots, account: &Account, name: &str, bytes: &[u8]) -> Result<(), Refusal> {
    if name == "settings.json" && parse_object(bytes).is_some_and(|v| looks_like_credentials(&v)) {
        return Err(Refusal::Invalid("Refusing to back up a credential-shaped settings file.".into()));
    }
    let dir = backup_dir(roots);
    std::fs::create_dir_all(&dir).map_err(|e| io_refusal("create the folder", &dir, &e))?;
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    backup_at(&dir, account, name, bytes, stamp)
}

fn backup_at(dir: &Path, account: &Account, name: &str, bytes: &[u8], stamp: u128) -> Result<(), Refusal> {
    // A second write in the same clock tick must not overwrite the only copy of the first.
    let mut dest = dir.join(format!("{stamp}-{}-{name}", account.slug));
    for n in 1..=BACKUPS {
        if !dest.try_exists().map_err(|e| io_refusal("inspect", &dest, &e))? {
            break;
        }
        dest = dir.join(format!("{stamp}-{n}-{}-{name}", account.slug));
    }
    crate::util::publish_new_private(&dest, bytes)?;
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    let suffix = format!("-{name}");
    names.retain(|n| n.ends_with(&suffix) && n.split_once('-').is_some_and(|(t, _)| t.parse::<u128>().is_ok()));
    names.sort_by_key(|n| n.split('-').next().and_then(|s| s.parse::<u128>().ok()).unwrap_or(0));
    for old in &names[..names.len().saturating_sub(BACKUPS)] {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    fn settings(account: &Account) -> Value {
        read_json(&account.cli_dir.join("settings.json")).unwrap_or(Value::Null)
    }

    fn write(account: &Account, value: Value) {
        put(&account.cli_dir.join("settings.json"), &value.to_string());
        // Distinct write times, newest last, whatever the file system's resolution.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    #[test]
    fn the_master_wins_the_first_sync_then_a_change_anywhere_goes_everywhere() {
        let t = TempDir::new("sync-settings");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        let share = Share::default();
        write(main, json!({"model": "opus", "enabledPlugins": {"switch-handover@x": true}}));
        write(work, json!({"model": "sonnet"}));
        let report = sync(&roots, &config, &share).unwrap();
        assert_eq!(report.settings, Some(("main".into(), vec!["work".into()])));
        assert_eq!(report.filled, ["home"], "it had none");
        assert!([work, home].iter().all(|a| settings(a) == settings(main)));
        assert_eq!(std::fs::read_dir(backup_dir(&roots)).unwrap().count(), 1, "work's own file was kept");

        // `/effort` in Work: Work's file goes to the others.
        write(work, json!({"model": "opus", "effortLevel": "high", "enabledPlugins": {"switch-handover@x": true}}));
        assert_eq!(sync(&roots, &config, &share).unwrap().settings.unwrap().0, "work");
        assert_eq!(settings(main)["effortLevel"], "high");
        assert_eq!(settings(home)["effortLevel"], "high");

        // Nothing changed: nothing is written.
        assert_eq!(sync(&roots, &config, &share).unwrap(), Report::default());

        // Two changed at once: the master's wins.
        write(main, json!({"model": "fable"}));
        write(home, json!({"model": "haiku"}));
        sync(&roots, &config, &share).unwrap();
        assert!([work, home].iter().all(|a| settings(a)["model"] == "fable"));
    }

    #[test]
    fn two_accounts_that_changed_different_settings_between_syncs_both_keep_their_change() {
        let t = TempDir::new("sync-both");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        let share = Share::default();
        write(main, json!({"model": "opus"}));
        sync(&roots, &config, &share).unwrap();
        // `/model` in Work and `/effort` in Home, then one sync.
        write(work, json!({"model": "sonnet"}));
        write(home, json!({"model": "opus", "effortLevel": "high"}));
        let report = sync(&roots, &config, &share).unwrap();
        for account in [main, work, home] {
            assert_eq!(settings(account), json!({"model": "sonnet", "effortLevel": "high"}), "{}", account.slug);
        }
        assert!(report.kept.is_none(), "different settings: nothing was in conflict");
    }

    #[test]
    fn of_two_other_accounts_that_changed_the_same_setting_the_newer_edit_stands() {
        let t = TempDir::new("sync-newer");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        let share = Share::default();
        write(main, json!({"model": "opus"}));
        sync(&roots, &config, &share).unwrap();
        // The master changes one setting; Work and then Home both change another one.
        write(main, json!({"model": "opus", "theme": "dark"}));
        write(work, json!({"model": "opus", "effortLevel": "low"}));
        std::thread::sleep(std::time::Duration::from_millis(60));
        write(home, json!({"model": "opus", "effortLevel": "high"}));
        sync(&roots, &config, &share).unwrap();
        for account in [main, work, home] {
            assert_eq!(settings(account)["effortLevel"], "high", "{}", account.slug);
            assert_eq!(settings(account)["theme"], "dark", "{}", account.slug);
        }
    }

    #[test]
    fn an_account_switched_off_keeps_its_own_and_a_broken_file_is_neither_copied_nor_replaced() {
        let t = TempDir::new("sync-off");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        let share = Share { master: "work".into(), off: vec!["home".into(), "work".into()], separate: Vec::new() };
        assert!(share.shares("work"), "the master always shares");
        write(main, json!({"model": "opus"}));
        write(work, json!({"model": "sonnet"}));
        write(home, json!({"model": "haiku"}));
        sync(&roots, &config, &share).unwrap();
        assert_eq!(settings(main)["model"], "sonnet", "the master's");
        assert_eq!(settings(home)["model"], "haiku", "switched off");

        put(&work.cli_dir.join("settings.json"), "{ not json");
        let report = sync(&roots, &config, &share).unwrap();
        assert_eq!(report.unreadable, ["work"]);
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("settings.json")).unwrap(), "{ not json");
        assert_eq!(settings(main)["model"], "sonnet");
    }

    #[test]
    fn only_the_listed_preferences_of_claude_json_are_shared() {
        let t = TempDir::new("sync-prefs");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let [main, work] = [&config.accounts[0], &config.accounts[1]];
        let main_json = crate::accounts::claude_json(&roots, main);
        let work_json = crate::accounts::claude_json(&roots, work);
        put(
            &main_json,
            &json!({"claudeInChromeDefaultEnabled": true, "numStartups": 5, "oauthAccount": {"a": 1}}).to_string(),
        );
        put(
            &work_json,
            &json!({"claudeInChromeDefaultEnabled": false, "numStartups": 2, "oauthAccount": {"b": 2}}).to_string(),
        );
        let report = sync(&roots, &config, &Share::default()).unwrap();
        assert_eq!(report.prefs, [("claudeInChromeDefaultEnabled".to_owned(), vec!["work".to_owned()])]);
        let work_now = read_json(&work_json).unwrap();
        assert_eq!(work_now["claudeInChromeDefaultEnabled"], true);
        assert_eq!(work_now["numStartups"], 2, "its own counters");
        assert_eq!(work_now["oauthAccount"], json!({"b": 2}), "its own login");

        // Turned off in Work: off everywhere.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut w = read_json(&work_json).unwrap();
        w["claudeInChromeDefaultEnabled"] = json!(false);
        put(&work_json, &w.to_string());
        sync(&roots, &config, &Share::default()).unwrap();
        assert_eq!(read_json(&main_json).unwrap()["claudeInChromeDefaultEnabled"], false);
    }
}

/// A Claude Code setting the app's own page edits. It is saved in the master account and goes
/// to every sharing account through [`sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Model,
    Effort,
    PermissionMode,
    Theme,
    Chrome,
    AutoCompact,
    Verbose,
}

impl Setting {
    /// Where it lives: in `settings.json` (true) or `.claude.json`, and its path there.
    fn place(self) -> (bool, &'static [&'static str]) {
        match self {
            Setting::Model => (true, &["model"]),
            Setting::Effort => (true, &["effortLevel"]),
            Setting::PermissionMode => (true, &["permissions", "defaultMode"]),
            Setting::Theme => (true, &["theme"]),
            Setting::Chrome => (false, &["claudeInChromeDefaultEnabled"]),
            Setting::AutoCompact => (false, &["autoCompactEnabled"]),
            Setting::Verbose => (false, &["verbose"]),
        }
    }
}

/// The account whose settings win a tie: the chosen master, or the first account.
pub fn master_account<'a>(config: &'a Config, share: &Share) -> Option<&'a Account> {
    config.accounts.iter().find(|a| a.slug == share.master).or_else(|| config.accounts.iter().find(|a| a.primary))
}

fn file_of(roots: &Roots, account: &Account, in_settings: bool) -> PathBuf {
    if in_settings { account.cli_dir.join("settings.json") } else { crate::accounts::claude_json(roots, account) }
}

/// The setting's value in the master account, if it is set.
pub fn get(roots: &Roots, config: &Config, setting: Setting) -> Option<Value> {
    let account = master_account(config, &config.settings_share)?;
    let (in_settings, path) = setting.place();
    let (root, _) = read_json_bom(&file_of(roots, account, in_settings))?;
    extract(&root, path)
}

/// Read each master file once. The returned lookup sees those values until
/// the next snapshot, even when another process changes the files meanwhile.
pub fn snapshot(roots: &Roots, config: &Config) -> impl Fn(Setting) -> Option<Value> + use<> {
    snapshot_with(roots, config, |file| read_json_bom(file).map(|(root, _)| root))
}

fn snapshot_with<F: FnMut(&Path) -> Option<Value>>(
    roots: &Roots,
    config: &Config,
    mut read: F,
) -> impl Fn(Setting) -> Option<Value> + use<F> {
    let account = master_account(config, &config.settings_share);
    let mut load = |settings| read(&file_of(roots, account?, settings));
    let settings = load(true);
    let preferences = load(false);
    move |setting| {
        let (in_settings, path) = setting.place();
        let root = if in_settings { &settings } else { &preferences };
        extract(root.as_ref()?, path)
    }
}

fn extract(mut value: &Value, path: &[&str]) -> Option<Value> {
    for key in path {
        value = value.get(key)?;
    }
    Some(value.clone()).filter(|v| !v.is_null())
}

/// What a change of the master's file did around the change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// The sync before the change: another account's change since the last sync, brought in first.
    pub first: Report,
    /// The sync after it, which shares the change. Its failed writes are the accounts that get
    /// the change only at a later sync.
    pub then: Report,
}

/// Runs `write`, a change of the master account's `part`, between two syncs and in this process's
/// sync turn. The first sync brings in another account's change since the last sync, which the
/// master's changed file would otherwise win over and lose; the second shares the change. Refused,
/// with nothing written, when writing now could still lose a change ([`unsafe_to_write`]); any
/// other failure of the syncs is reported, and does not stop the change.
fn around_master(
    roots: &Roots,
    config: &Config,
    master: &Account,
    part: Part,
    write: impl FnOnce() -> Result<Intent<'static>, Refusal>,
) -> Result<Saved, Refusal> {
    let _turn = turn();
    let share = &config.settings_share;
    let _lock = sync_lock(roots, config, share)?;
    let first = sync_in_turn(roots, config, share);
    if let Some(why) = unsafe_to_write(config, &first, master, part) {
        return Err(Refusal::Invalid(format!("Nothing was changed, because {why}. Try again in a moment.")));
    }
    let intent = write()?;
    let then = sync_after(roots, config, share, intent);
    Ok(Saved { first, then })
}

/// Sets (or, with `None`, removes) the setting in the master account, then brings the sharing
/// accounts in line, as [`around_master`] says. A file that is not a JSON object is refused, never
/// replaced.
pub fn set(roots: &Roots, config: &Config, setting: Setting, value: Option<Value>) -> Result<Saved, Refusal> {
    let account = master_account(config, &config.settings_share)
        .ok_or_else(|| Refusal::Invalid("There is no account to save Claude Code's settings in.".into()))?;
    let (in_settings, path) = setting.place();
    let part = if in_settings { Part::Settings } else { Part::Prefs };
    let file = file_of(roots, account, in_settings);
    around_master(roots, config, account, part, || {
        let _lock = if in_settings {
            None
        } else {
            crate::cc_config::refuse_if_running(roots, config, account, false)?;
            crate::util::ensure_parent(&file)?;
            Some(crate::cc_config::ConfigLock::take(&file)?)
        };
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_refusal("read", &file, &e)),
        };
        let body = bytes.as_deref().map(|b| b.strip_prefix(BOM).unwrap_or(b)).filter(|b| !b.trim_ascii().is_empty());
        if in_settings {
            check_master(roots, config, bytes.as_deref())?;
        }
        let mut root = match body {
            Some(body) => match serde_json::from_slice::<Value>(body) {
                Ok(v @ Value::Object(_)) => v,
                _ => {
                    return Err(Refusal::Invalid(format!(
                        "{} is not valid JSON, so it was left as it is. Fix it or remove it first.",
                        file.display()
                    )));
                }
            },
            None if !in_settings => {
                return Err(Refusal::Invalid("The account has no readable .claude.json yet.".into()));
            }
            None => Value::Object(Map::new()),
        };
        let reset = value.is_none();
        crate::cc_config::edit(&mut root, &path.join("."), value)?;
        if in_settings && let Some(before) = &bytes {
            backup_bytes(roots, account, "settings.json", before)?;
        }
        replace_json(&file, bytes.as_deref(), &root)?;
        Ok(
            if reset
                && !in_settings
                && let [key] = path
            {
                Intent::ResetPref(key)
            } else if reset && in_settings && root.as_object().is_some_and(Map::is_empty) {
                Intent::ResetSettings
            } else {
                Intent::Sync
            },
        )
    })
}

#[cfg(test)]
mod setting_tests {
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    #[test]
    fn snapshot_reads_each_master_file_once_even_for_repeated_lookups() {
        let t = TempDir::new("sync-snapshot");
        let roots = t.roots();
        let mut config = config_with(&roots, &[("work", "Work")]);
        config.settings_share.master = "work".into();
        let work = &config.accounts[1];
        let settings = file_of(&roots, work, true);
        let prefs = file_of(&roots, work, false);
        put(&settings, r#"{"model":"opus","permissions":{"defaultMode":"plan"},"theme":null}"#);
        put(&prefs, r#"{"verbose":false,"autoCompactEnabled":true}"#);
        let mut reads = Vec::new();
        {
            let lookup = snapshot_with(&roots, &config, |file| {
                reads.push(file.to_owned());
                read_json_bom(file).map(|(root, _)| root)
            });
            for setting in [
                Setting::Model,
                Setting::PermissionMode,
                Setting::Theme,
                Setting::AutoCompact,
                Setting::Verbose,
                Setting::Chrome,
            ] {
                assert_eq!(lookup(setting), get(&roots, &config, setting));
            }
            put(&settings, "{}");
            put(&prefs, "{}");
            assert_eq!(lookup(Setting::Model), Some(json!("opus")));
            assert_eq!(lookup(Setting::Verbose), Some(json!(false)));
        }
        assert_eq!(reads, [settings, prefs]);
        let fresh = snapshot(&roots, &config);
        assert_eq!(fresh(Setting::Model), None);
        assert_eq!(fresh(Setting::Verbose), None);
    }

    #[test]
    fn a_setting_is_saved_in_the_master_and_reaches_every_sharing_account() {
        let t = TempDir::new("sync-set");
        let roots = t.roots();
        let mut config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        config.settings_share = Share { master: "work".into(), off: vec!["home".into()], separate: Vec::new() };
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        put(&home.cli_dir.join("settings.json"), r#"{"model":"haiku"}"#);
        put(&crate::accounts::claude_json(&roots, main), r#"{"numStartups":3}"#);
        put(&crate::accounts::claude_json(&roots, work), r#"{"numStartups":9}"#);

        set(&roots, &config, Setting::PermissionMode, Some(json!("acceptEdits"))).unwrap();
        set(&roots, &config, Setting::Model, Some(json!("opus"))).unwrap();
        set(&roots, &config, Setting::Chrome, Some(json!(true))).unwrap();
        assert_eq!(get(&roots, &config, Setting::Model), Some(json!("opus")));
        let main_settings = read_json(&main.cli_dir.join("settings.json")).unwrap();
        assert_eq!(main_settings["permissions"]["defaultMode"], "acceptEdits");
        assert_eq!(main_settings["model"], "opus");
        assert_eq!(read_json(&work.cli_dir.join("settings.json")).unwrap(), main_settings);
        assert_eq!(read_json(&home.cli_dir.join("settings.json")).unwrap()["model"], "haiku", "keeps its own");
        let main_json = read_json(&crate::accounts::claude_json(&roots, main)).unwrap();
        assert_eq!(
            (main_json["claudeInChromeDefaultEnabled"].clone(), main_json["numStartups"].clone()),
            (json!(true), json!(3))
        );

        // Back to Claude Code's default: the key goes, everywhere.
        set(&roots, &config, Setting::Model, None).unwrap();
        assert_eq!(get(&roots, &config, Setting::Model), None);
        assert!(read_json(&main.cli_dir.join("settings.json")).unwrap().get("model").is_none());

        put(&work.cli_dir.join("settings.json"), "{ broken");
        assert!(set(&roots, &config, Setting::Theme, Some(json!("light"))).is_err());
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("settings.json")).unwrap(), "{ broken");
    }

    #[test]
    fn another_accounts_change_since_the_last_sync_is_brought_in_before_a_setting_is_saved() {
        let t = TempDir::new("sync-set-first");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let [main, work] = [&config.accounts[0], &config.accounts[1]];
        put(&main.cli_dir.join("settings.json"), r#"{"model":"opus"}"#);
        sync(&roots, &config, &config.settings_share).unwrap();
        // `/effort` in Work, not yet synced; then a setting saved in the master.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&work.cli_dir.join("settings.json"), r#"{"model":"opus","effortLevel":"high"}"#);
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light"))).unwrap();
        assert_eq!(saved.first.settings, Some(("work".into(), vec!["main".into()])), "said");
        assert_eq!(saved.then.settings, Some(("main".into(), vec!["work".into()])));
        for account in [main, work] {
            let value = read_json(&account.cli_dir.join("settings.json")).unwrap();
            assert_eq!((value["effortLevel"].clone(), value["theme"].clone()), (json!("high"), json!("light")));
        }
    }
}

#[cfg(test)]
mod fill_tests {
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    fn full() -> Value {
        json!({"model": "opus", "hooks": {"Stop": []}, "env": {"A": "1"}, "statusLine": {"type": "command"}})
    }

    /// Main, Work and Home sharing, all holding `full()`, synced.
    fn shared() -> (TempDir, Roots, Config) {
        let t = TempDir::new("sync-fill");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        for account in &config.accounts {
            put(&account.cli_dir.join("settings.json"), &full().to_string());
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        (t, roots, config)
    }

    fn settings(account: &Account) -> Value {
        read_json(&account.cli_dir.join("settings.json")).unwrap_or(Value::Null)
    }

    #[test]
    fn a_deleted_or_emptied_file_is_filled_with_the_shared_settings_and_never_spreads() {
        for emptied in [false, true] {
            let (_t, roots, config) = shared();
            let main = &config.accounts[0];
            let path = main.cli_dir.join("settings.json");
            if emptied {
                put(&path, "");
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            let report = sync(&roots, &config, &config.settings_share).unwrap();
            assert_eq!(report.filled, ["main"], "emptied: {emptied}");
            assert_eq!(report.settings, None);
            assert!(config.accounts.iter().all(|a| settings(a) == full()), "emptied: {emptied}");
        }
    }

    #[test]
    fn a_file_from_an_account_that_had_none_at_the_last_sync_does_not_replace_the_shared_settings() {
        let (_t, roots, mut config) = shared();
        config.settings_share.off = vec!["home".into()];
        sync(&roots, &config, &config.settings_share).unwrap();
        // Home joins with a file of one key, as Claude Code makes one from nothing.
        let home = config.accounts[2].clone();
        put(&home.cli_dir.join("settings.json"), r#"{"model":"haiku"}"#);
        config.settings_share.off.clear();
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.settings, Some(("main".into(), vec!["home".into()])));
        assert!(config.accounts.iter().all(|a| settings(a) == full()));
    }

    #[test]
    fn a_byte_order_mark_is_read_past_and_kept() {
        let (_t, roots, config) = shared();
        let main = &config.accounts[0];
        let mut changed = full();
        changed["model"] = json!("fable");
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&main.cli_dir.join("settings.json"), &format!("\u{feff}{changed}"));
        let work = &config.accounts[1];
        put(&work.cli_dir.join("settings.json"), &format!("\u{feff}{}", full()));
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert!(report.unreadable.is_empty(), "{report:?}");
        assert_eq!(report.settings, Some(("main".into(), vec!["work".into(), "home".into()])));
        let bytes = std::fs::read(work.cli_dir.join("settings.json")).unwrap();
        assert!(bytes.starts_with(BOM), "Work's mark kept");
        assert_eq!(serde_json::from_slice::<Value>(&bytes[3..]).unwrap(), changed);
        assert_eq!(settings(&config.accounts[2]), changed);
    }

    #[test]
    fn a_setting_saved_with_the_masters_file_missing_keeps_every_key() {
        let (_t, roots, config) = shared();
        std::fs::remove_file(config.accounts[0].cli_dir.join("settings.json")).unwrap();
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light"))).unwrap();
        assert_eq!(saved.first.filled, ["main"]);
        let mut expected = full();
        expected["theme"] = json!("light");
        assert!(config.accounts.iter().all(|a| settings(a) == expected));
    }

    #[test]
    fn a_setting_is_refused_while_an_account_cannot_be_read_and_saved_past_an_unrelated_failure() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        // Work mid-save (or broken): its change could be lost, so nothing is written.
        put(&work.cli_dir.join("settings.json"), "{ \"model\": ");
        let before = std::fs::read(main.cli_dir.join("settings.json")).unwrap();
        let e = set(&roots, &config, Setting::Theme, Some(json!("light"))).unwrap_err();
        assert!(e.to_string().contains("Work"), "{e}");
        assert_eq!(std::fs::read(main.cli_dir.join("settings.json")).unwrap(), before, "nothing written");

        // Home read-only: the setting is saved anyway, and Home's failure is reported.
        put(&work.cli_dir.join("settings.json"), &full().to_string());
        let path = home.cli_dir.join("settings.json");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light")));
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        let saved = saved.unwrap();
        assert_eq!(settings(&main)["theme"], "light");
        assert_eq!(settings(&work)["theme"], "light");
        assert!(saved.then.failed.iter().any(|f| f.slug == "home" && f.part == Part::Settings), "{saved:?}");
    }

    #[test]
    fn a_sync_waits_for_the_turn_of_a_change_of_the_masters_file() {
        let (_t, roots, config) = shared();
        let turn = turn();
        let (roots2, config2) = (roots.clone(), config.clone());
        let other = std::thread::spawn(move || sync(&roots2, &config2, &config2.settings_share).map(|_| ()));
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!other.is_finished(), "waits while the turn is held");
        drop(turn);
        other.join().unwrap().unwrap();
    }

    #[test]
    fn a_config_with_the_removed_memory_records_loads_and_two_windows_still_merge() {
        // A build that added the linked folder to Claude Code's settings kept records here.
        let old = json!({
            "master": "work",
            "off": ["home"],
            "memoryDirs": false,
            "memoryDirsAdded": [{"file": "C:/a/settings.json", "dir": "C:/a/projects"}],
            "memoryDirsFaults": [{"file": "C:/b/settings.json", "dir": "C:/a/projects", "fault": "left"}],
            "memoryDirsRemoved": ["C:/a/projects"],
        });
        let share = Share::read(&old);
        assert_eq!(share, Share { master: "work".into(), off: vec!["home".into()], separate: Vec::new() });
        assert_eq!(share.json(), json!({"master": "work", "off": ["home"]}));

        // Through the config file: it loads, the next change of the sharing drops the records, and
        // two windows that changed different fields do not refuse each other.
        let t = TempDir::new("share-old");
        let roots = t.roots();
        put(&roots.config_file(), &json!({"settingsShare": old, "showHidden": true}).to_string());
        let config = crate::config::load(&roots);
        assert_eq!(config.settings_share, share);
        assert!(config.show_hidden, "the rest of the file is read as before");
        let mut one = config.clone();
        one.settings_share.master = "main".into();
        crate::config::save_changes(&roots, &config, &one).unwrap();
        let mut two = config.clone();
        two.settings_share.off.clear();
        let saved = crate::config::save_changes(&roots, &config, &two).unwrap();
        assert_eq!(saved.settings_share, Share::default());
        let file = read_json(&roots.config_file()).unwrap();
        assert_eq!(file["settingsShare"], json!({"master": "main", "off": []}), "the old records are gone");
        // The same field changed in both windows is still refused.
        let mut three = config.clone();
        three.settings_share.master = "home".into();
        assert!(crate::config::save_changes(&roots, &config, &three).is_err());
    }

    fn read_only(path: &Path, on: bool) {
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(on);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn an_account_that_could_not_be_written_is_behind_and_does_not_undo_the_change() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let path = home.cli_dir.join("settings.json");
        read_only(&path, true);
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light")));
        // Home still holds the settings from before. That is no change of Home's: the next syncs
        // must not take it for one and put the others back.
        let again: Vec<Report> = (0..2).map(|_| sync_in_turn(&roots, &config, &config.settings_share)).collect();
        let kept = (settings(&main)["theme"].clone(), settings(&work)["theme"].clone(), settings(&home));
        read_only(&path, false);
        assert!(saved.unwrap().then.failed.iter().any(|f| f.slug == "home" && f.part == Part::Settings));
        assert_eq!(kept, (json!("light"), json!("light"), full()));
        for report in &again {
            assert_eq!(report.settings, None, "nothing went anywhere");
            assert!(report.failed.iter().any(|f| f.slug == "home" && f.part == Part::Settings), "tried again");
        }

        // Writable again: Home gets what the others have.
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.settings, Some(("main".into(), vec!["home".into()])));
        assert_eq!(settings(&home)["theme"], "light");
        // And a change made in Home afterwards goes to the others as any change does.
        let mut changed = settings(&home);
        changed["effortLevel"] = json!("high");
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&path, &changed.to_string());
        assert_eq!(sync(&roots, &config, &config.settings_share).unwrap().settings.unwrap().0, "home");
        assert_eq!(settings(&main), changed);
    }

    #[test]
    fn a_change_made_in_an_account_that_is_behind_still_goes_to_the_others() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let path = home.cli_dir.join("settings.json");
        read_only(&path, true);
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light")));
        read_only(&path, false);
        saved.unwrap();
        // `/effort` in Home before the next sync: its file is a change now, made on top of the old
        // settings. It goes to the others, and the theme Home missed is not put back.
        let mut changed = full();
        changed["effortLevel"] = json!("high");
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&path, &changed.to_string());
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.settings.as_ref().unwrap().0, "home");
        assert_eq!(report.kept, None, "the two changed different settings");
        let mut both = changed.clone();
        both["theme"] = json!("light");
        for account in [&main, &work, &home] {
            assert_eq!(settings(account), both, "{}", account.slug);
        }
        assert_eq!(sync(&roots, &config, &config.settings_share).unwrap(), Report::default(), "and it is settled");

        // Both changed the same setting: Home's edit is the newer one and stays, by name. What
        // only one of them changed is kept from each, also inside `env`.
        read_only(&path, true);
        let saved = [(Setting::Theme, "dark"), (Setting::Model, "sonnet")]
            .map(|(setting, value)| set(&roots, &config, setting, Some(json!(value))).is_ok());
        read_only(&path, false);
        assert_eq!(saved, [true, true]);
        let mut changed = both.clone();
        changed["theme"] = json!("solar");
        changed["env"]["B"] = json!("2");
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&path, &changed.to_string());
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.kept, Some(("home".into(), vec!["theme".into()])));
        let mut joined = changed.clone();
        joined["model"] = json!("sonnet");
        for account in [&main, &work, &home] {
            assert_eq!(settings(account), joined, "{}", account.slug);
        }

        // The same change made by hand in the account that is behind is no change at all.
        read_only(&path, true);
        let saved = set(&roots, &config, Setting::Effort, Some(json!("low")));
        read_only(&path, false);
        saved.unwrap();
        put(&path, &settings(&main).to_string());
        assert_eq!(sync(&roots, &config, &config.settings_share).unwrap(), Report::default());
    }

    #[test]
    fn an_account_that_is_behind_and_cannot_be_read_at_a_sync_is_still_behind_after_it() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let path = home.cli_dir.join("settings.json");
        read_only(&path, true);
        let saved = set(&roots, &config, Setting::Theme, Some(json!("light")));
        read_only(&path, false);
        saved.unwrap();
        // Home's file cannot be read at the next syncs (caught while it is being saved, say).
        put(&path, "{\"model\": ");
        for _ in 0..2 {
            let report = sync(&roots, &config, &config.settings_share).unwrap();
            assert_eq!(report.unreadable, ["home"]);
        }
        // Then it holds the old settings again. Still no change of Home's: it gets the theme.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&path, &full().to_string());
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.settings, Some(("main".into(), vec!["home".into()])));
        for account in [&main, &work, &home] {
            assert_eq!(settings(account)["theme"], "light", "{}", account.slug);
        }
        // An account that left the sharing is forgotten: back in, it is a new member.
        read_only(&path, true);
        let saved = set(&roots, &config, Setting::Theme, Some(json!("dark")));
        read_only(&path, false);
        saved.unwrap();
        let mut without = config.clone();
        without.settings_share.off = vec!["home".into()];
        sync(&roots, &without, &without.settings_share).unwrap();
        let state = read_json(&state_file(&roots)).unwrap();
        assert_eq!(state["behind"], json!({}));
        sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(settings(&main)["theme"], "dark");
        assert_eq!(settings(&home)["theme"], "dark");
    }

    #[test]
    fn a_claude_json_that_is_behind_and_missing_or_unreadable_at_a_sync_is_still_behind_after_it() {
        for missing in [true, false] {
            let (_t, roots, config) = shared();
            let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
            let file = |account: &Account| crate::accounts::claude_json(&roots, account);
            let pref = |account: &Account| read_json(&file(account)).unwrap()["verbose"].clone();
            let old = r#"{"verbose":false,"numStartups":1}"#;
            for account in [&main, &work, &home] {
                put(&file(account), old);
            }
            sync(&roots, &config, &config.settings_share).unwrap();
            read_only(&file(&home), true);
            let saved = set(&roots, &config, Setting::Verbose, Some(json!(true)));
            read_only(&file(&home), false);
            saved.unwrap();
            // Home's file is not there, or not JSON, at the next syncs.
            if missing {
                std::fs::remove_file(file(&home)).unwrap();
            } else {
                put(&file(&home), "{\"verbose\": ");
            }
            for _ in 0..2 {
                let report = sync(&roots, &config, &config.settings_share).unwrap();
                assert_eq!(report.unreadable_prefs.len(), usize::from(!missing));
                assert!(report.prefs.is_empty(), "missing: {missing}");
            }
            // Then it holds the old value again. Still no change of Home's.
            std::thread::sleep(std::time::Duration::from_millis(20));
            put(&file(&home), old);
            let report = sync(&roots, &config, &config.settings_share).unwrap();
            assert_eq!(report.prefs, [("verbose".to_owned(), vec!["home".to_owned()])], "missing: {missing}");
            assert_eq!((pref(&main), pref(&work), pref(&home)), (json!(true), json!(true), json!(true)));
        }
    }

    #[test]
    fn a_claude_json_with_a_byte_order_mark_is_synced_and_keeps_its_mark() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let file = |account: &Account| crate::accounts::claude_json(&roots, account);
        let marked = |text: &str| [BOM, text.as_bytes()].concat();
        let read = |account: &Account| {
            let bytes = std::fs::read(file(account)).unwrap();
            let value: Value = serde_json::from_slice(bytes.strip_prefix(BOM).unwrap_or(&bytes)).unwrap();
            (bytes.starts_with(BOM), value)
        };
        // The master's and Home's files have a mark, Work's has none.
        for account in [&main, &home] {
            std::fs::write(file(account), marked(r#"{"verbose":false,"numStartups":1}"#)).unwrap();
        }
        put(&file(&work), r#"{"verbose":false,"numStartups":2}"#);
        sync(&roots, &config, &config.settings_share).unwrap();

        // Turned on in Work: it reaches both files with a mark, which keep it and their other keys.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&file(&work), r#"{"verbose":true,"numStartups":2}"#);
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.prefs, [("verbose".to_owned(), vec!["main".to_owned(), "home".to_owned()])]);
        for account in [&main, &home] {
            assert_eq!(read(account), (true, json!({"verbose": true, "numStartups": 1})), "{}", account.slug);
        }
        // The app's own page reads the master's value past the mark and saves it with the mark.
        assert_eq!(get(&roots, &config, Setting::Verbose), Some(json!(true)));
        let saved = set(&roots, &config, Setting::Verbose, Some(json!(false))).unwrap();
        assert!(saved.then.failed.is_empty());
        assert_eq!(read(&main), (true, json!({"verbose": false, "numStartups": 1})));
        assert_eq!(read(&home), (true, json!({"verbose": false, "numStartups": 1})));
        assert_eq!(read(&work), (false, json!({"verbose": false, "numStartups": 2})));
    }

    #[test]
    fn a_claude_json_that_could_not_be_written_is_behind_and_does_not_undo_the_preference() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let file = |account: &Account| crate::accounts::claude_json(&roots, account);
        let pref = |account: &Account| read_json(&file(account)).unwrap()["verbose"].clone();
        for account in [&main, &work, &home] {
            put(&file(account), r#"{"verbose":false,"numStartups":1}"#);
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        read_only(&file(&home), true);
        let saved = set(&roots, &config, Setting::Verbose, Some(json!(true)));
        let again: Vec<Report> = (0..2).map(|_| sync_in_turn(&roots, &config, &config.settings_share)).collect();
        let kept = (pref(&main), pref(&work), pref(&home));
        read_only(&file(&home), false);
        let then = saved.unwrap().then;
        assert!(then.failed.iter().any(|f| f.slug == "home" && f.part == Part::Prefs));
        assert_eq!(then.prefs, [("verbose".to_owned(), vec!["work".to_owned()])], "only the file that was written");
        assert_eq!(kept, (json!(true), json!(true), json!(false)), "Home's old value did not come back");
        for report in &again {
            assert!(report.failed.iter().any(|f| f.slug == "home" && f.part == Part::Prefs), "tried again");
            assert!(report.prefs.is_empty(), "a write that failed is not said as made");
            assert!(!report.spread());
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(pref(&home), json!(true));
        assert_eq!(read_json(&file(&home)).unwrap()["numStartups"], 1, "nothing else of the file changed");
        // Turned off in Home afterwards: off everywhere, as any change.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&file(&home), r#"{"verbose":false,"numStartups":1}"#);
        sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(pref(&main), json!(false));
    }

    fn mcp_file(roots: &Roots, account: &Account) -> PathBuf {
        crate::accounts::claude_json(roots, account)
    }

    fn mcp_of(roots: &Roots, account: &Account) -> Value {
        read_json_bom(&mcp_file(roots, account)).unwrap().0["mcpServers"].clone()
    }

    fn opencode(env: bool) -> Value {
        let mut server = json!({"command": "node", "args": ["opencode.js"]});
        if env {
            server["env"] = json!({"OPENCODE_TASKS": "1"});
        }
        json!({"opencode": server})
    }

    #[test]
    fn the_user_scope_mcp_servers_follow_the_master_and_a_change_anywhere_and_nothing_else_moves() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        let projects = json!({"C:/x": {"mcpServers": {"own": {"command": "p"}}, "n": 1}});
        put(&mcp_file(&roots, &main), &json!({"mcpServers": opencode(true), "numStartups": 9}).to_string());
        put(
            &mcp_file(&roots, &work),
            &json!({"mcpServers": opencode(false), "numStartups": 2, "projects": projects}).to_string(),
        );
        // A file with a byte-order mark: kept.
        let mut bytes = BOM.to_vec();
        bytes.extend(json!({"numStartups": 3}).to_string().into_bytes());
        std::fs::write(mcp_file(&roots, &home), bytes).unwrap();

        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.prefs, [(MCP.to_owned(), vec!["work".to_owned(), "home".to_owned()])]);
        assert!([&main, &work, &home].iter().all(|a| mcp_of(&roots, a) == opencode(true)), "the master's won");
        let w = read_json(&mcp_file(&roots, &work)).unwrap();
        assert_eq!((&w["numStartups"], &w["projects"]), (&json!(2), &projects), "the rest of the file");
        assert!(std::fs::read(mcp_file(&roots, &home)).unwrap().starts_with(BOM));
        assert_eq!(read_json_bom(&mcp_file(&roots, &home)).unwrap().0["numStartups"], 3);
        assert_eq!(sync(&roots, &config, &config.settings_share).unwrap(), Report::default());

        // A server added in Work goes to the others.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut servers = opencode(true);
        servers["web"] = json!({"type": "http", "url": "https://example.invalid"});
        let mut w = read_json(&mcp_file(&roots, &work)).unwrap();
        w["mcpServers"] = servers.clone();
        put(&mcp_file(&roots, &work), &w.to_string());
        sync(&roots, &config, &config.settings_share).unwrap();
        assert!([&main, &home].iter().all(|a| mcp_of(&roots, a) == servers));
        // The variable lost again in Home (as happened): that is a change, and goes everywhere too.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut h = read_json_bom(&mcp_file(&roots, &home)).unwrap().0;
        h["mcpServers"]["opencode"].as_object_mut().unwrap().remove("env");
        put(&mcp_file(&roots, &home), &h.to_string());
        sync(&roots, &config, &config.settings_share).unwrap();
        assert!(mcp_of(&roots, &main)["opencode"].get("env").is_none());
    }

    #[test]
    fn mcp_servers_never_spread_from_a_missing_empty_or_unreadable_file() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        for account in [&main, &work, &home] {
            put(&mcp_file(&roots, account), &json!({"mcpServers": opencode(true)}).to_string());
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Main (the master) has no key, Work an empty list, Home a file that is not JSON.
        put(&mcp_file(&roots, &main), r#"{"numStartups":1}"#);
        put(&mcp_file(&roots, &work), r#"{"mcpServers":{}}"#);
        put(&mcp_file(&roots, &home), "{ not json");
        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(report.unreadable_prefs, ["home"]);
        assert_eq!(std::fs::read_to_string(mcp_file(&roots, &home)).unwrap(), "{ not json");
        // Nothing spread from them (Main and Work are left as they are), and Home is untouched.
        assert!(!report.spread());
        assert_eq!(read_json(&mcp_file(&roots, &main)).unwrap(), json!({"numStartups": 1}));
        assert_eq!(read_json(&mcp_file(&roots, &work)).unwrap(), json!({"mcpServers": {}}));
        std::fs::remove_file(mcp_file(&roots, &home)).unwrap();
        assert!(!sync(&roots, &config, &config.settings_share).unwrap().spread());
        assert!(!mcp_file(&roots, &home).exists(), "ordinary sync does not make a missing file");
        // Home is readable again: it supplies a healthy copy to fill the two gaps.
        put(&mcp_file(&roots, &home), &json!({"mcpServers": opencode(true)}).to_string());
        assert!(sync(&roots, &config, &config.settings_share).unwrap().spread());
        assert_eq!(read_json(&mcp_file(&roots, &main)).unwrap(), json!({"numStartups": 1,"mcpServers":opencode(true)}));
        assert_eq!(mcp_of(&roots, &work), opencode(true));
    }

    #[test]
    fn mcp_servers_in_a_file_that_could_not_be_written_are_behind_and_do_not_undo_the_change() {
        let (_t, roots, config) = shared();
        let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
        for account in [&main, &work, &home] {
            put(&mcp_file(&roots, account), &json!({"mcpServers": opencode(false)}).to_string());
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&mcp_file(&roots, &main), &json!({"mcpServers": opencode(true)}).to_string());
        read_only(&mcp_file(&roots, &home), true);
        let first = sync(&roots, &config, &config.settings_share).unwrap_err();
        let again = sync_in_turn(&roots, &config, &config.settings_share);
        read_only(&mcp_file(&roots, &home), false);
        assert!(matches!(first, Refusal::Io(_)));
        assert!(again.failed.iter().any(|f| f.slug == "home" && f.part == Part::Prefs));
        assert_eq!(mcp_of(&roots, &main), opencode(true), "Home's old list did not come back");
        assert_eq!(mcp_of(&roots, &work), opencode(true));
        sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(mcp_of(&roots, &home), opencode(true));
    }
}
