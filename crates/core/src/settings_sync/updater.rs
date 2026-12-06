//! Claude Code's own updater, switched off or on in every account: the one key
//! `env.DISABLE_AUTOUPDATER` of each account's `settings.json` (Settings › Claude Code › Updates).
//! The native installer does not honour `.claude.json`'s old `autoUpdates: false`; this variable
//! it does. Switch updates Claude Code itself at its start, only to checked versions.
//!
//! Written under the settings sync's turn and lock: a sync first (another account's change since
//! the last one comes in, not overwritten), then the master and every account that keeps its own
//! settings are edited (each replaced file backed up first; nothing else in it changes), then a
//! sync shares the master's file with the accounts that share. A file that already says what is
//! wanted is not written at all, so the owner's own `"DISABLE_AUTOUPDATER": "1"` stays as it is.

use serde_json::{Map, Value};

use super::{BOM, Failed, Part, backup_bytes, members, replace_json, sync_after, sync_in_turn, sync_lock, turn};
use crate::util::io_refusal;
use crate::{Account, Config, Refusal, Roots};

/// The variable Claude Code's native installer reads.
pub const KEY: &str = "DISABLE_AUTOUPDATER";

/// Where the accounts stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The accounts whose `settings.json` switches the updater off.
    pub off: Vec<String>,
    /// The accounts whose file does not (or that have none).
    pub on: Vec<String>,
    /// The accounts whose file is not a JSON object (left alone).
    pub unreadable: Vec<String>,
}

impl State {
    /// Off in every account that could be read (and at least one).
    pub fn all_off(&self) -> bool {
        self.on.is_empty() && !self.off.is_empty()
    }
}

/// Whether a settings object switches the updater off: the variable set to anything but empty,
/// `0` or `false`, as Claude Code reads an environment variable.
pub fn switched_off(root: &Value) -> bool {
    match root.get("env").and_then(|e| e.get(KEY)) {
        Some(Value::String(s)) => !matches!(s.trim().to_ascii_lowercase().as_str(), "" | "0" | "false"),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    }
}

fn read(account: &Account) -> Result<Option<(Vec<u8>, Value)>, String> {
    let file = account.cli_dir.join("settings.json");
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_refusal("read", &file, &e).to_string()),
    };
    let body = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    if body.trim_ascii().is_empty() {
        return Ok(Some((bytes, Value::Object(Map::new()))));
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(v @ Value::Object(_)) => Ok(Some((bytes, v))),
        _ => Err(format!("{} is not a JSON object, so it was left as it is", file.display())),
    }
}

/// Where every account stands now.
pub fn state(config: &Config) -> State {
    let mut state = State { off: Vec::new(), on: Vec::new(), unreadable: Vec::new() };
    for account in &config.accounts {
        match read(account) {
            Ok(Some((_, root))) if switched_off(&root) => state.off.push(account.slug.clone()),
            Ok(_) => state.on.push(account.slug.clone()),
            Err(_) => state.unreadable.push(account.slug.clone()),
        }
    }
    state
}

/// What a change wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// Accounts whose file was edited here, or reached by the sync after.
    pub written: Vec<String>,
    /// Accounts whose file already said it.
    pub already: Vec<String>,
    pub failed: Vec<Failed>,
}

/// Switches Claude Code's updater off (`off`) or on in every account (module docs).
pub fn set(roots: &Roots, config: &Config, off: bool) -> Result<Written, Refusal> {
    let _turn = turn();
    let share = &config.settings_share;
    let _lock = sync_lock(roots, config, share)?;
    let first = sync_in_turn(roots, config, share);
    let (master, sharing) = members(config, share);
    if let Some(master_account) = config.accounts.iter().find(|a| a.slug == master)
        && let Some(why) = super::unsafe_to_write(config, &first, master_account, Part::Settings)
    {
        return Err(Refusal::Invalid(format!("Nothing was changed, because {why}. Try again in a moment.")));
    }
    let mut out = Written::default();
    // The master stands for the accounts that share; the sync after brings them its file.
    let edited: Vec<&Account> =
        config.accounts.iter().filter(|a| a.slug == master || !sharing.iter().any(|s| s.slug == a.slug)).collect();
    for account in edited {
        match edit(roots, account, off) {
            Ok(true) => out.written.push(account.slug.clone()),
            Ok(false) => out.already.push(account.slug.clone()),
            Err(why) => out.failed.push(Failed { slug: account.slug.clone(), part: Part::Settings, why }),
        }
    }
    let then = sync_after(roots, config, share, super::Intent::Sync);
    if let Some((_, to)) = &then.settings {
        for slug in to {
            if !out.written.contains(slug) {
                out.written.push(slug.clone());
            }
        }
    }
    let sharing_slugs: Vec<&str> = sharing.iter().map(|a| a.slug.as_str()).filter(|s| *s != master).collect();
    if out.already.iter().any(|s| s == master) {
        // The master already said it: so did the accounts that share it (the first sync).
        for slug in &sharing_slugs {
            if !out.written.iter().any(|w| w == slug) {
                out.already.push((*slug).to_owned());
            }
        }
    }
    out.failed.extend(then.failed.into_iter().filter(|f| f.part != Part::Prefs));
    Ok(out)
}

/// A new account that keeps its own settings, added while the updater is off in every account
/// (Switch manages Claude Code's updates): the key is written into it too, as [`set`] would, so
/// it cannot update the shared `claude.exe` by itself. False when nothing was written.
pub(crate) fn follow_for_new(roots: &Roots, before: &State, account: &Account) -> Result<bool, String> {
    if !before.all_off() {
        return Ok(false);
    }
    edit(roots, account, true)
}

/// Sets or removes the one key in one account's file; false when it already said it.
fn edit(roots: &Roots, account: &Account, off: bool) -> Result<bool, String> {
    let file = account.cli_dir.join("settings.json");
    let (bytes, mut root) = match read(account)? {
        Some((bytes, root)) => (Some(bytes), root),
        None if off => (None, Value::Object(Map::new())),
        None => return Ok(false),
    };
    let has = root.get("env").and_then(|e| e.get(KEY)).is_some();
    if (off && switched_off(&root)) || (!off && !has) {
        return Ok(false);
    }
    let object = root.as_object_mut().expect("read gives objects");
    if off {
        let env = object.entry("env").or_insert_with(|| Value::Object(Map::new()));
        let Some(env) = env.as_object_mut() else {
            return Err(format!("{}'s env is not an object, so it was left as it is", file.display()));
        };
        env.insert(KEY.into(), Value::String("1".into()));
    } else if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
        env.remove(KEY);
    }
    if let Some(before) = &bytes {
        backup_bytes(roots, account, "settings.json", before).map_err(|e| e.to_string())?;
    } else {
        crate::util::ensure_parent(&file).map_err(|e| e.to_string())?;
    }
    replace_json(&file, bytes.as_deref(), &root).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_sync::{Share, backup_dir, sync};
    use crate::util::read_json;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    fn settings(account: &Account) -> std::path::PathBuf {
        account.cli_dir.join("settings.json")
    }

    #[test]
    fn the_updater_is_switched_off_in_every_account_by_its_one_key_with_a_backup() {
        let t = TempDir::new("updater-off");
        let roots = t.roots();
        let mut config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        config.settings_share = Share { master: "main".into(), off: vec!["home".into()], separate: Vec::new() };
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        let shared = r#"{"model":"opus","autoUpdatesChannel":"latest","env":{"FOO":"bar"}}"#;
        put(&settings(main), shared);
        put(&settings(work), shared);
        // An account of its own, with a byte-order mark and no env.
        put(&settings(home), "\u{feff}{\"theme\":\"light\"}");
        sync(&roots, &config, &config.settings_share).unwrap();
        assert!(!state(&config).all_off());

        let written = set(&roots, &config, true).unwrap();
        assert_eq!(written.written, ["main", "home", "work"]);
        assert!(written.failed.is_empty(), "{:?}", written.failed);
        for account in [main, work] {
            let v = read_json(&settings(account)).unwrap();
            assert_eq!(v["env"], json!({"FOO": "bar", "DISABLE_AUTOUPDATER": "1"}));
            assert_eq!((v["model"].clone(), v["autoUpdatesChannel"].clone()), (json!("opus"), json!("latest")));
        }
        let raw = std::fs::read(settings(home)).unwrap();
        assert!(raw.starts_with(BOM), "its byte-order mark stays");
        let v: Value = serde_json::from_slice(&raw[3..]).unwrap();
        assert_eq!(v, json!({"theme": "light", "env": {"DISABLE_AUTOUPDATER": "1"}}));
        assert!(state(&config).all_off());
        let backups = std::fs::read_dir(backup_dir(&roots)).unwrap().count();
        assert!(backups >= 2, "the replaced files were backed up");

        // Already there (the owner set it by hand, as "1" or otherwise): nothing is written.
        put(&settings(home), r#"{"env":{"DISABLE_AUTOUPDATER":"true"}}"#);
        let before: Vec<Vec<u8>> = [main, work, home].iter().map(|a| std::fs::read(settings(a)).unwrap()).collect();
        let again = set(&roots, &config, true).unwrap();
        assert!(again.written.is_empty(), "{again:?}");
        assert_eq!(again.already.len(), 3, "{again:?}");
        let after: Vec<Vec<u8>> = [main, work, home].iter().map(|a| std::fs::read(settings(a)).unwrap()).collect();
        assert_eq!(before, after);
        assert_eq!(std::fs::read_dir(backup_dir(&roots)).unwrap().count(), backups, "no backup either");

        // On again: only the key goes; env and the rest stay.
        set(&roots, &config, false).unwrap();
        assert_eq!(read_json(&settings(work)).unwrap()["env"], json!({"FOO": "bar"}));
        assert_eq!(read_json(&settings(home)).unwrap()["env"], json!({}));
        assert!(state(&config).off.is_empty());
    }

    #[test]
    fn a_file_that_is_not_json_is_left_alone_and_an_account_without_one_gets_the_key() {
        let t = TempDir::new("updater-bad");
        let roots = t.roots();
        let mut config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        config.settings_share =
            Share { master: "main".into(), off: vec!["work".into(), "home".into()], separate: Vec::new() };
        let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
        put(&settings(work), "{ broken");
        put(&settings(home), r#"{"env":"not an object"}"#);
        let written = set(&roots, &config, true).unwrap();
        assert_eq!(written.written, ["main"]);
        assert_eq!(read_json(&settings(main)).unwrap(), json!({"env": {"DISABLE_AUTOUPDATER": "1"}}));
        assert_eq!(std::fs::read_to_string(settings(work)).unwrap(), "{ broken");
        let failed: Vec<&str> = written.failed.iter().map(|f| f.slug.as_str()).collect();
        assert_eq!(failed, ["work", "home"]);
        assert_eq!(state(&config).unreadable, ["work"]);
        // Switching on with no file anywhere writes nothing.
        let t = TempDir::new("updater-none");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        assert!(set(&roots, &config, false).unwrap().written.is_empty());
        assert!(!settings(&config.accounts[0]).exists());
    }

    /// After a rollback by hand (2026-12-02): `autoUpdatesChannel` taken out of the files does not
    /// come back from another account's copy or from the sync's record.
    #[test]
    fn the_sync_does_not_carry_auto_updates_channel_back_once_it_was_taken_out() {
        let t = TempDir::new("updater-channel");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let accounts: Vec<&Account> = config.accounts.iter().collect();
        let before = r#"{"model":"opus","autoUpdatesChannel":"latest"}"#;
        for a in &accounts {
            put(&settings(a), before);
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        let channel = |a: &Account| read_json(&settings(a)).unwrap().get("autoUpdatesChannel").cloned();

        // Taken out in one account that is not the master: it goes from the others.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&settings(accounts[1]), r#"{"model":"opus","env":{"DISABLE_AUTOUPDATER":"1"}}"#);
        sync(&roots, &config, &config.settings_share).unwrap();
        for a in &accounts {
            assert_eq!(channel(a), None, "{}", a.slug);
            assert!(switched_off(&read_json(&settings(a)).unwrap()), "{}", a.slug);
        }

        // Put back in the master only, then taken out by hand in every file (as on 2026-12-02,
        // each file edited): the master's file wins, which has none.
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&settings(accounts[0]), r#"{"model":"opus","autoUpdatesChannel":"latest"}"#);
        sync(&roots, &config, &config.settings_share).unwrap();
        assert_eq!(channel(accounts[2]), Some(json!("latest")));
        std::thread::sleep(std::time::Duration::from_millis(20));
        for a in &accounts {
            put(&settings(a), r#"{"model":"opus","env":{"DISABLE_AUTOUPDATER":"1"}}"#);
        }
        sync(&roots, &config, &config.settings_share).unwrap();
        sync(&roots, &config, &config.settings_share).unwrap();
        for a in &accounts {
            assert_eq!(channel(a), None, "{}", a.slug);
        }
        // And switching the updater off now finds it there and writes nothing.
        assert!(set(&roots, &config, true).unwrap().written.is_empty());
    }
}
