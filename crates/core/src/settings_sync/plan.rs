//! Decide the whole turn from snapshots. Save the decision and the old copies before
//! replacing any file: even if Switch stops halfway, a retry knows which copies are old.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    settings: Option<Value>,
    prefs: Map<String, Value>,
    present: Option<Vec<String>>,
    pref_present: Option<Vec<String>>,
    #[serde(default)]
    behind: BTreeMap<String, Value>,
    #[serde(default)]
    behind_prefs: BTreeMap<String, Map<String, Value>>,
}

impl Record {
    fn load(path: &Path) -> Result<Option<Self>, Refusal> {
        crate::util::check_parent(path, false)?;
        crate::util::regular_target(path)?;
        let (bytes, _) = match crate::util::read_regular_bounded(path, SETTINGS_FILE_LIMIT) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_refusal("read", path, &e)),
        };
        let invalid = || Refusal::Invalid("The settings sync record is damaged; no account was changed.".into());
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if !raw.get("settings").is_some_and(|s| s.is_null() || s.is_object()) {
            return Err(invalid());
        }
        let record: Self = serde_json::from_value(raw).map_err(|_| invalid())?;
        if record.behind.values().any(|v| !v.is_null() && !v.is_object()) {
            return Err(invalid());
        }
        if record.settings.as_ref().is_some_and(looks_like_credentials)
            || record.behind.values().any(looks_like_credentials)
        {
            return Err(invalid());
        }
        Ok(Some(record))
    }

    fn save(&self, path: &Path) -> Result<(), Refusal> {
        if self.settings.as_ref().is_some_and(looks_like_credentials)
            || self.behind.values().any(looks_like_credentials)
        {
            return Err(Refusal::Invalid("Refusing to record credential-shaped settings.".into()));
        }
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|_| Refusal::Invalid("Could not encode sync record.".into()))?;
        crate::util::write_private(path, &bytes)?;
        crate::util::settle(path);
        Ok(())
    }
}

struct FileCopy<'a> {
    account: &'a Account,
    path: PathBuf,
    bytes: Option<Vec<u8>>,
    object: Option<Value>,
    time: SystemTime,
}

impl<'a> FileCopy<'a> {
    fn read(
        account: &'a Account,
        path: PathBuf,
        prefs: bool,
        credential_ids: &[crate::util::FileId],
    ) -> Result<Self, ()> {
        let limit = if prefs { PREFS_FILE_LIMIT } else { SETTINGS_FILE_LIMIT };
        for attempt in 0..2 {
            if crate::util::check_parent(&path, false).is_err() {
                return Err(());
            }
            let opened = match crate::util::open_regular_file(&path) {
                Ok(file) => Some(file),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err(()),
            };
            let (bytes, time) = match opened {
                Some(file) => {
                    if let Some(id) = crate::util::file_id(&file)
                        && (credential_ids.contains(&id)
                            || path.parent().and_then(|dir| crate::util::path_file_id(&dir.join(".credentials.json")))
                                == Some(id))
                    {
                        return Err(());
                    }
                    let (bytes, meta) = crate::util::read_file_bounded(&file, limit).map_err(|_| ())?;
                    (Some(bytes), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH))
                }
                None => (None, SystemTime::UNIX_EPOCH),
            };
            let body = bytes.as_deref().unwrap_or_default();
            let body = body.strip_prefix(BOM).unwrap_or(body);
            let object = if bytes.is_none() || (!prefs && body.trim_ascii().is_empty()) {
                None
            } else {
                match serde_json::from_slice::<Value>(body) {
                    Ok(v @ Value::Object(_)) => {
                        if !prefs && looks_like_credentials(&v) {
                            return Err(());
                        }
                        Some(v)
                    }
                    Err(_) if !prefs && attempt == 0 => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        continue;
                    }
                    _ => return Err(()),
                }
            };
            return Ok(Self { account, time, path, bytes, object });
        }
        Err(())
    }

    fn pref(&self, key: &str) -> Option<&Value> {
        self.object.as_ref()?.get(key)
    }
}

fn known(list: &Option<Vec<String>>, account: &Account) -> bool {
    list.as_ref().is_none_or(|v| v.contains(&account.slug))
}

/// The pre-save sync brought the master here. Do not start a one-key replacement if the CLI
/// cleared or replaced that file between the sync and the page's read.
pub(crate) fn check_master(roots: &Roots, config: &Config, bytes: Option<&[u8]>) -> Result<(), Refusal> {
    if members(config, &config.settings_share).1.len() < 2 {
        return Ok(());
    }
    let expected = Record::load(&state_file(roots))?.and_then(|r| r.settings);
    let current = bytes.and_then(parse_object);
    if current != expected
        && (expected.is_some() || current.as_ref().is_some_and(|v| v.as_object().is_some_and(|m| !m.is_empty())))
    {
        return Err(changed());
    }
    Ok(())
}

fn valid(key: &str, v: &Value) -> bool {
    if key == MCP {
        v.as_object().is_some_and(|m| !m.is_empty() && m.values().all(Value::is_object))
    } else {
        !v.is_null()
    }
}

struct PrefFile<'a> {
    file: FileCopy<'a>,
    changes: Map<String, Value>,
}

impl PrefFile<'_> {
    fn apply(&self, roots: &Roots, config: &Config) -> Result<(), Refusal> {
        let f = &self.file;
        crate::cc_config::refuse_if_running(roots, config, f.account, false)?;
        crate::util::ensure_parent(&f.path)?;
        let _lock = crate::cc_config::ConfigLock::take(&f.path)?;
        if f.bytes.is_none() {
            return crate::share::seed_mcp(&f.path, self.changes.get(MCP).ok_or_else(changed)?);
        }
        let file = crate::util::open_regular_file(&f.path).map_err(|e| io_refusal("read", &f.path, &e))?;
        let cred_ids = credential_store_ids(roots, config);
        if let Some(id) = crate::util::file_id(&file)
            && (cred_ids.contains(&id)
                || f.path.parent().and_then(|dir| crate::util::path_file_id(&dir.join(".credentials.json")))
                    == Some(id))
        {
            return Err(Refusal::Invalid("Refusing to read a credential store as preferences.".into()));
        }
        let (bytes, _) =
            crate::util::read_file_bounded(&file, PREFS_FILE_LIMIT).map_err(|e| io_refusal("read", &f.path, &e))?;
        let mut now = parse_object(&bytes).ok_or_else(changed)?;
        for (key, value) in &self.changes {
            if now.get(key) != f.pref(key) {
                return Err(changed());
            }
            if value.is_null() {
                if let Some(map) = now.as_object_mut() {
                    map.shift_remove(key);
                }
            } else {
                now[key] = value.clone();
            }
        }
        replace_json(&f.path, Some(&bytes), &now)
    }
}

fn choose_pref(key: &str, files: &[PrefFile<'_>], old: &Record, master: &str) -> Option<Value> {
    let last = old.prefs.get(key).filter(|v| valid(key, v));
    let mut candidates = Vec::new();
    for f in files.iter().map(|p| &p.file) {
        let Some(now) = f.pref(key).filter(|v| valid(key, v)) else { continue };
        if last.is_some() && !known(&old.pref_present, f.account) {
            continue;
        }
        let held = old.behind_prefs.get(&f.account.slug).and_then(|m| m.get(key));
        if held == Some(now) || Some(now) == last {
            continue;
        }
        candidates.push((f, held.or(last), now));
    }
    if candidates.is_empty() {
        return None;
    }
    // Highest priority last. With no history, prefer the first account in config order after the master.
    candidates.reverse();
    candidates.sort_by_key(|(f, ..)| (f.account.slug == master, last.map(|_| f.time)));
    if key != MCP {
        return candidates.last().map(|(_, _, v)| (*v).clone());
    }
    let mut merged = last.cloned();
    for (_, base, now) in candidates {
        // The account's old list is its base, including when it missed a write. One level only:
        // never combine one definition's command with another's args, environment or credentials.
        merged = crate::merge::three_way(base.filter(|v| valid(MCP, v)), merged.as_ref(), Some(now), 1).value;
    }
    merged
}

pub(super) fn run(
    roots: &Roots,
    config: &Config,
    share: &Share,
    intent: Intent<'_>,
    report: &mut Report,
) -> Result<(), Refusal> {
    let path = state_file(roots);
    let (master, members) = members(config, share);
    let previous = Record::load(&path)?;
    let marker = path.with_extension("started");
    crate::util::regular_target(&marker)?;
    let started = marker.try_exists().map_err(|e| io_refusal("inspect", &marker, &e))?;
    if started && previous.is_none() {
        return Err(Refusal::Invalid(
            "The settings sync record is missing. Restore settings-sync.json before syncing again.".into(),
        ));
    }
    if members.len() < 2 && previous.is_none() {
        return Ok(());
    }
    let first_run = Record::default();
    let old = previous.as_ref().unwrap_or(&first_run);
    let mut next = Record::default();
    let mut present = Vec::new();
    let mut pref_present = Vec::new();
    let mut settings = Vec::new();
    let mut prefs = Vec::new();
    let mut eligible = Vec::new();
    let mut conflicts = BTreeMap::new();
    let last = old.settings.as_ref();
    let empty = |v: &Value| v.as_object().is_some_and(Map::is_empty);
    let credential_ids = credential_store_ids(roots, config);
    for a in &members {
        let slug = &a.slug;
        match FileCopy::read(a, a.cli_dir.join("settings.json"), false, &credential_ids) {
            Ok(mut f) => {
                // A JSON object cleared by the settings page is an explicit reset. An empty
                // object found by a later ordinary scan is not a vote to erase other files.
                if f.object.as_ref().is_some_and(empty)
                    && !last.is_some_and(empty)
                    && !(intent == Intent::ResetSettings && a.slug == master)
                {
                    f.object = None;
                }
                let held = old.behind.get(slug);
                if let Some(now) = &f.object
                    && (last.is_none() || known(&old.present, a))
                    && held != Some(now)
                    && !held.is_some_and(Value::is_null)
                    && Some(now) != last
                {
                    let value = if let (Some(held), Some(last)) = (held, last) {
                        let (joined, kept) = join_behind(held, now, last);
                        conflicts.insert(slug.as_str(), kept);
                        joined
                    } else {
                        now.clone()
                    };
                    if Some(&value) != last {
                        eligible.push((*a, value, f.time));
                    }
                }
                settings.push(f);
            }
            Err(()) => {
                report.unreadable.push(slug.clone());
                if known(&old.present, a)
                    && let Some(base) = old.behind.get(slug).or(last)
                {
                    next.behind.insert(slug.clone(), base.clone());
                    present.push(slug.clone());
                }
            }
        }
        let file = FileCopy::read(a, crate::accounts::claude_json(roots, a), true, &credential_ids);
        let missing = file.as_ref().is_ok_and(|f| f.object.is_none());
        if file.is_err() {
            report.unreadable_prefs.push(slug.clone());
        }
        if let Ok(f) = file
            && (!missing || (!a.primary && intent == Intent::Seed(slug)))
        {
            if !missing {
                pref_present.push(slug.clone());
            }
            prefs.push(PrefFile { file: f, changes: Map::new() });
        } else if known(&old.pref_present, a) || old.behind_prefs.contains_key(slug) {
            if !missing && old.pref_present.is_some() && known(&old.pref_present, a) {
                pref_present.push(slug.clone());
            }
            // Even an account not previously behind can miss *this* decision.
            let mut held = old.prefs.clone();
            held.extend(old.behind_prefs.get(slug).cloned().unwrap_or_default());
            if !held.is_empty() {
                next.behind_prefs.insert(slug.clone(), held);
            }
        }
    }
    // A new master wins ties, then the newest changed file (config order on the first sync).
    eligible.reverse();
    // Two accounts that both changed since the last sync: the winner's file is the base, and what
    // the other changed (a different setting) is joined in, newest first, so one change is not
    // dropped silently (2026-12-01 review). Where both changed the same setting the winner stays,
    // and among the others the newer edit stands. A reset from the settings page takes in nothing.
    let mut winner = None;
    if let Some(top) = (0..eligible.len()).max_by_key(|&i| (eligible[i].0.slug == master, last.map(|_| eligible[i].2)))
    {
        let mut winning = eligible.swap_remove(top);
        if let Some(base) = last.filter(|_| intent != Intent::ResetSettings) {
            eligible.sort_by_key(|(_, _, time)| std::cmp::Reverse(*time));
            for (_, value, _) in eligible {
                let (joined, kept) = join_behind(base, &winning.1, &value);
                if !kept.is_empty() {
                    conflicts.entry(winning.0.slug.as_str()).or_default().extend(kept);
                }
                winning.1 = joined;
            }
        }
        winner = Some(winning);
    }
    let source = winner.as_ref().map_or(master, |(a, ..)| &a.slug);
    if let Some(kept) = conflicts.get(source).filter(|k| !k.is_empty()) {
        report.kept = Some((source.to_owned(), kept.clone()));
    }
    next.settings = winner.as_ref().map(|(_, v, _)| v.clone()).or_else(|| last.cloned());
    let mut jobs = Vec::new();
    for f in settings {
        let slug = &f.account.slug;
        if f.object.is_some() {
            present.push(slug.clone());
        }
        if next.settings.is_some() && f.object != next.settings {
            next.behind.insert(slug.clone(), f.object.clone().unwrap_or(Value::Null));
            jobs.push(f);
        }
    }
    next.present = Some(present);
    next.pref_present = Some(pref_present);
    for key in PREFS.into_iter().chain([MCP]) {
        let reset = intent == Intent::ResetPref(key)
            && prefs
                .iter()
                .any(|p| p.file.account.slug == master && p.file.object.is_some() && p.file.pref(key).is_none());
        let win = if reset { Some(Value::Null) } else { choose_pref(key, &prefs, old, master) };
        let Some(value) =
            win.as_ref().or_else(|| old.prefs.get(key).filter(|v| valid(key, v) || (key != MCP && v.is_null())))
        else {
            continue;
        };
        let live_source = win.is_some() || prefs.iter().any(|p| p.file.pref(key) == Some(value) && valid(key, value));
        next.prefs.insert(key.into(), value.clone());
        for p in &mut prefs {
            let f = &p.file;
            if f.object.is_none() && (key != MCP || !valid(MCP, value) || !live_source) {
                continue;
            }
            let slug = &f.account.slug;
            let held = old.behind_prefs.get(slug).and_then(|m| m.get(key));
            // Merely reading a returning account does not bring it in line. Without a
            // source or a pending write, its private list must not become a vote next turn.
            if !live_source
                && held.is_none()
                && !known(&old.pref_present, f.account)
                && f.pref(key).is_some_and(|v| valid(key, v) && v != value)
                && let Some(present) = next.pref_present.as_mut()
            {
                present.retain(|s| s != slug);
            }
            if f.pref(key) != (!value.is_null()).then_some(value)
                && (win.is_some()
                    || held.is_some()
                    || live_source
                        && (f.pref(key).is_none_or(|v| !valid(key, v)) || !known(&old.pref_present, f.account)))
            {
                next.behind_prefs
                    .entry(slug.clone())
                    .or_default()
                    .insert(key.into(), f.pref(key).cloned().unwrap_or(Value::Null));
                p.changes.insert(key.into(), value.clone());
            }
        }
    }
    // Don't mark an unread account behind for a value it hasn't actually missed.
    for held in next.behind_prefs.values_mut() {
        held.retain(|key, v| next.prefs.get(key) != Some(v));
    }
    next.behind_prefs.retain(|_, v| !v.is_empty());
    next.behind.retain(|_, v| Some(&*v) != next.settings.as_ref());
    if previous.as_ref() != Some(&next) {
        next.save(&path)?;
    }
    if !started {
        crate::util::publish_new_private(&marker, b"Settings sync has a saved record.\n")?;
        crate::util::settle(&marker);
    }
    apply_settings(roots, jobs, source, &mut next, report);
    apply_preferences(roots, config, prefs, &mut next, report);
    if report.spread() {
        next.save(&path)?;
    }
    Ok(())
}

fn apply_settings(roots: &Roots, jobs: Vec<FileCopy<'_>>, source: &str, next: &mut Record, report: &mut Report) {
    if let Some(value) = &next.settings {
        if looks_like_credentials(value) {
            for f in jobs {
                report.failed.push(Failed {
                    slug: f.account.slug.clone(),
                    part: Part::Settings,
                    why: "Refusing to distribute credential-shaped settings.".into(),
                });
            }
            return;
        }
        let mut to = Vec::new();
        for f in jobs {
            let slug = &f.account.slug;
            let result = (|| {
                if let Some(bytes) = &f.bytes {
                    backup_bytes(roots, f.account, "settings.json", bytes)?;
                }
                replace_json(&f.path, f.bytes.as_deref(), value)
            })();
            match result {
                Ok(()) => {
                    next.behind.remove(slug);
                    if f.object.is_none() {
                        next.present.get_or_insert_with(Vec::new).push(slug.clone());
                        report.filled.push(slug.clone());
                    } else {
                        to.push(slug.clone());
                    }
                }
                Err(e) => report.failed.push(Failed { slug: slug.clone(), part: Part::Settings, why: e.to_string() }),
            }
        }
        if !to.is_empty() {
            report.settings = Some((source.into(), to));
        }
    }
}

fn apply_preferences(roots: &Roots, config: &Config, prefs: Vec<PrefFile<'_>>, next: &mut Record, report: &mut Report) {
    let mut wrote = BTreeMap::<String, Vec<String>>::new();
    for p in prefs.into_iter().filter(|p| !p.changes.is_empty()) {
        let slug = &p.file.account.slug;
        match p.apply(roots, config) {
            Ok(()) => {
                next.behind_prefs.remove(slug);
                if p.file.bytes.is_none() {
                    next.pref_present.get_or_insert_with(Vec::new).push(slug.clone());
                }
                for key in p.changes.keys() {
                    wrote.entry(key.clone()).or_default().push(slug.clone());
                }
            }
            Err(e) => report.failed.push(Failed { slug: slug.clone(), part: Part::Prefs, why: e.to_string() }),
        }
    }
    for key in PREFS.into_iter().chain([MCP]) {
        if let Some(to) = wrote.remove(key) {
            report.prefs.push((key.into(), to));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    #[test]
    fn cli_write_between_election_and_lock_preserves_other_keys_and_refuses_a_changed_key() {
        let temp = TempDir::new("prefs-reread");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let account = &config.accounts[1];
        let path = crate::accounts::claude_json(&roots, account);
        put(&path, r#"{"verbose":false,"numStartups":1}"#);
        let planned = PrefFile {
            file: FileCopy::read(account, path.clone(), true, &[]).unwrap(),
            changes: Map::from_iter([("verbose".into(), json!(true))]),
        };
        put(&path, "\u{feff}{\"verbose\":false,\"oauthAccount\":{\"local\":2},\"numStartups\":7}");
        planned.apply(&roots, &config).unwrap();
        assert_eq!(
            read_json_bom(&path),
            Some((json!({"verbose":true,"oauthAccount":{"local":2},"numStartups":7}), true))
        );

        let changed_by_cli = r#"{"numStartups":8,"oauthAccount":{"local":3}}"#;
        put(&path, changed_by_cli);
        assert!(planned.apply(&roots, &config).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), changed_by_cli);
    }

    #[test]
    fn master_removed_after_presync_cannot_become_a_one_key_replacement() {
        let temp = TempDir::new("master-reread");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let path = config.accounts[0].cli_dir.join("settings.json");
        put(&path, r#"{"model":"custom","other":1}"#);
        sync(&roots, &config, &config.settings_share).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(check_master(&roots, &config, None).is_err());
    }

    #[test]
    fn credential_shaped_settings_are_not_recorded_backed_up_or_distributed() {
        let temp = TempDir::new("cred-shape-sync");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let master_settings = config.accounts[0].cli_dir.join("settings.json");
        let work_settings = config.accounts[1].cli_dir.join("settings.json");
        put(&master_settings, r#"{"claudeAiOauth":{"accessToken":"tok-a","refreshToken":"tok-r"}}"#);
        put(&work_settings, r#"{"theme":"dark"}"#);

        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert!(report.unreadable.contains(&"main".to_owned()));
        assert_eq!(read_json(&work_settings), Some(json!({"theme": "dark"})));
        let record = read_json(&state_file(&roots)).unwrap();
        assert_eq!(record["settings"], json!({"theme": "dark"}));
        assert!(!looks_like_credentials(&record));
    }

    #[test]
    fn settings_hard_linked_to_credentials_file_is_rejected() {
        let temp = TempDir::new("cred-hardlink-sync");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let cred = config.accounts[0].cli_dir.join(".credentials.json");
        let master_settings = config.accounts[0].cli_dir.join("settings.json");
        let work_settings = config.accounts[1].cli_dir.join("settings.json");
        // Even with non-credential JSON keys, matching the identity of .credentials.json must be rejected.
        put(&cred, r#"{"opaque":"secret"}"#);
        std::fs::hard_link(&cred, &master_settings).unwrap();
        put(&work_settings, r#"{"theme":"light"}"#);

        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert!(report.unreadable.contains(&"main".to_owned()));
        assert_eq!(read_json(&work_settings), Some(json!({"theme": "light"})));
    }

    #[test]
    fn settings_symlink_to_credentials_file_is_rejected() {
        let temp = TempDir::new("cred-symlink-sync");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let cred = config.accounts[0].cli_dir.join(".credentials.json");
        let master_settings = config.accounts[0].cli_dir.join("settings.json");
        let work_settings = config.accounts[1].cli_dir.join("settings.json");
        put(&cred, r#"{"opaque":"secret"}"#);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&cred, &master_settings);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&cred, &master_settings);
        if let Err(e) = made {
            eprintln!("skipped: no file symlink can be made here ({e})");
            return;
        }
        put(&work_settings, r#"{"theme":"light"}"#);

        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert!(report.unreadable.contains(&"main".to_owned()));
        assert_eq!(read_json(&work_settings), Some(json!({"theme": "light"})));
    }

    #[test]
    fn oversized_settings_file_is_rejected_as_unreadable() {
        let temp = TempDir::new("oversized-settings-sync");
        let roots = temp.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let master_settings = config.accounts[0].cli_dir.join("settings.json");
        std::fs::create_dir_all(master_settings.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(&master_settings).unwrap();
        std::io::Write::write_all(&mut file, b"{\"a\":\"").unwrap();
        std::io::copy(&mut std::io::Read::take(std::io::repeat(b'x'), SETTINGS_FILE_LIMIT as u64), &mut file).unwrap();
        std::io::Write::write_all(&mut file, b"\"}").unwrap();
        drop(file);

        let report = sync(&roots, &config, &config.settings_share).unwrap();
        assert!(report.unreadable.contains(&"main".to_owned()));
    }
}
