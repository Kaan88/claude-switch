//! Duplicate CLI login detection, non-secret `accountUuid` → address memory, and the message
//! shown when a session's owner matches no current account in Switch.
//!
//! Never reads `.credentials.json`, tokens or API keys: only the non-secret `oauthAccount`
//! (`accountUuid`, `emailAddress`, `displayName`) block of `.claude.json` and its backups.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};

use crate::{Account, AccountStatus, Refusal, Roots};

/// Name of Switch's own non-secret login memory file inside its data folder.
pub const KNOWN_LOGINS_FILE: &str = "account-logins.json";

/// Cap on backup files read per folder when looking up an unknown session owner.
const BACKUP_SCAN_LIMIT: usize = 50;

/// One account in a [`DuplicateLogin`] group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateAccount {
    pub slug: String,
    pub name: String,
}

/// Two or more Switch accounts signed in to the same Claude Code `oauthAccount.accountUuid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateLogin {
    pub uuid: String,
    pub email: Option<String>,
    pub accounts: Vec<DuplicateAccount>,
}

impl DuplicateLogin {
    /// Names of the other accounts in this group (excluding `slug`).
    pub fn other_names(&self, slug: &str) -> Vec<&str> {
        self.accounts.iter().filter(|a| a.slug != slug).map(|a| a.name.as_str()).collect()
    }

    /// Every account name in this group joined naturally ("A and B", "A, B and C").
    pub fn account_names(&self) -> String {
        let names: Vec<&str> = self.accounts.iter().map(|a| a.name.as_str()).collect();
        join_names(&names)
    }

    /// Plain warning sentence naming every account in this group and the login email when known.
    pub fn summary(&self) -> String {
        let names = self.account_names();
        match self.email.as_deref() {
            Some(email) => format!("{names} are signed in to the same login ({email})."),
            None => format!("{names} are signed in to the same login."),
        }
    }

    /// Short note for an account dropdown entry (e.g. `"same login as Work (user@example.com)"`).
    pub fn dropdown_note(&self, slug: &str) -> String {
        let others = join_names(&self.other_names(slug));
        match self.email.as_deref() {
            Some(email) => format!("same login as {others} ({email})"),
            None => format!("same login as {others}"),
        }
    }
}

fn join_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_string(),
        [a, b] => format!("{a} and {b}"),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// Finds groups of two or more accounts signed in to the same CLI `oauthAccount.accountUuid`,
/// using already-scanned [`AccountStatus`] values (safe on the window thread).
pub fn duplicate_logins_from_statuses(
    accounts: &[Account],
    statuses: &HashMap<String, AccountStatus>,
) -> Vec<DuplicateLogin> {
    let mut order: Vec<String> = Vec::new();
    let mut by_uuid: HashMap<String, DuplicateLogin> = HashMap::new();
    for a in accounts {
        let Some(status) = statuses.get(&a.slug) else { continue };
        if !status.cli_logged_in {
            continue;
        }
        let Some(uuid) = status.account_uuid.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
            continue;
        };
        let entry = by_uuid.entry(uuid.to_string()).or_insert_with(|| {
            order.push(uuid.to_string());
            DuplicateLogin { uuid: uuid.to_string(), email: None, accounts: Vec::new() }
        });
        if entry.email.is_none() {
            entry.email = status.email.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_string);
        }
        entry.accounts.push(DuplicateAccount { slug: a.slug.clone(), name: a.name.clone() });
    }
    order.into_iter().filter_map(|u| by_uuid.remove(&u)).filter(|g| g.accounts.len() >= 2).collect()
}

/// Standalone duplicate-login check that reads each account's `.claude.json` through
/// [`super::read_launch_profile`]. Missing or broken files are skipped.
pub fn duplicate_logins(roots: &Roots, accounts: &[Account]) -> Vec<DuplicateLogin> {
    let statuses: HashMap<String, AccountStatus> =
        accounts.iter().filter_map(|a| Some((a.slug.clone(), super::read_launch_profile(roots, a)?.status))).collect();
    duplicate_logins_from_statuses(accounts, &statuses)
}

/// Non-secret identity remembered for a Claude Code `oauthAccount.accountUuid`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KnownLogin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(rename = "displayName", default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Switch account slug where this login UUID was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Remembered `accountUuid` → address/account mapping stored in Switch's own data folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownLogins {
    pub logins: BTreeMap<String, KnownLogin>,
}

/// Path to Switch's remembered login file: `<data>/account-logins.json`.
pub fn known_logins_path(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name(KNOWN_LOGINS_FILE)
}

fn clean_opt(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

impl KnownLogins {
    /// Loads Switch's remembered logins from disk. Missing or damaged files yield an empty map.
    pub fn load(roots: &Roots) -> Self {
        #[derive(serde::Deserialize)]
        struct File {
            #[serde(default)]
            logins: BTreeMap<String, KnownLogin>,
        }
        let path = known_logins_path(roots);
        let Ok(bytes) = crate::read_bounded(&path, crate::APP_FILE_LIMIT) else {
            return Self::default();
        };
        let Ok(file) = serde_json::from_slice::<File>(&bytes) else {
            return Self::default();
        };
        let logins = file
            .logins
            .into_iter()
            .filter_map(|(uuid, entry)| {
                let uuid = uuid.trim().to_string();
                if uuid.is_empty() {
                    return None;
                }
                let cleaned = KnownLogin {
                    email: clean_opt(entry.email.as_deref()),
                    display_name: clean_opt(entry.display_name.as_deref()),
                    account: clean_opt(entry.account.as_deref()),
                };
                if cleaned.email.is_none() && cleaned.display_name.is_none() && cleaned.account.is_none() {
                    return None;
                }
                Some((uuid, cleaned))
            })
            .collect();
        Self { logins }
    }

    /// Writes the remembered logins atomically to Switch's data folder.
    pub fn save(&self, roots: &Roots) -> Result<(), Refusal> {
        let path = known_logins_path(roots);
        let value = serde_json::json!({
            "version": 1,
            "logins": self.logins,
        });
        let bytes = crate::util::json_bytes(&path, &value)?;
        crate::util::write_private(&path, &bytes)
    }

    pub fn get(&self, uuid: &str) -> Option<&KnownLogin> {
        self.logins.get(uuid)
    }

    /// Remembers a live `oauthAccount` observation. Returns `true` if anything changed.
    /// Never erases an existing email or display name when the new observation omits it.
    pub fn remember(
        &mut self,
        uuid: &str,
        email: Option<&str>,
        display_name: Option<&str>,
        account_slug: Option<&str>,
    ) -> bool {
        self.remember_inner(uuid, email, display_name, account_slug, true)
    }

    fn remember_inner(
        &mut self,
        uuid: &str,
        email: Option<&str>,
        display_name: Option<&str>,
        account_slug: Option<&str>,
        overwrite_existing: bool,
    ) -> bool {
        let uuid = uuid.trim();
        if uuid.is_empty() {
            return false;
        }
        let email = clean_opt(email);
        let display_name = clean_opt(display_name);
        let account = clean_opt(account_slug);
        if email.is_none() && display_name.is_none() && account.is_none() {
            return false;
        }
        let mut changed = false;
        let entry = self.logins.entry(uuid.to_string()).or_insert_with(|| {
            changed = true;
            KnownLogin::default()
        });
        if email.is_some() && (overwrite_existing || entry.email.is_none()) && entry.email != email {
            entry.email = email;
            changed = true;
        }
        if display_name.is_some()
            && (overwrite_existing || entry.display_name.is_none())
            && entry.display_name != display_name
        {
            entry.display_name = display_name;
            changed = true;
        }
        if account.is_some() && (overwrite_existing || entry.account.is_none()) && entry.account != account {
            entry.account = account;
            changed = true;
        }
        changed
    }

    /// Remembers a live [`AccountStatus`] when it carries a CLI `accountUuid`.
    pub fn remember_status(&mut self, slug: &str, status: &AccountStatus) -> bool {
        let Some(uuid) = status.account_uuid.as_deref() else { return false };
        self.remember(uuid, status.email.as_deref(), status.display_name.as_deref(), Some(slug))
    }

    /// Scans each account's `.claude.json` backups (`<cli_dir>/backups/.claude.json.backup.*`)
    /// and Switch's `settings-backups/*-claude.json` for any `wanted_uuids` whose email is not
    /// yet known. Runs on a worker thread; missing or broken files are ignored.
    pub fn learn_from_backups(&mut self, roots: &Roots, accounts: &[Account], wanted_uuids: &HashSet<&str>) -> bool {
        let still_missing =
            |this: &Self| wanted_uuids.iter().any(|u| this.logins.get(*u).is_none_or(|e| e.email.is_none()));
        if !still_missing(self) {
            return false;
        }
        let mut changed = false;
        // 1. Each account's own Claude Code backups: `<cli_dir>/backups/.claude.json.backup.*`.
        for account in accounts {
            let dir = account.cli_dir.join("backups");
            for path in backup_files(&dir, |name| name.starts_with(".claude.json.backup.")) {
                if let Some((uuid, email, display_name)) = read_oauth_identity(&path)
                    && wanted_uuids.contains(uuid.as_str())
                    && self.remember_inner(&uuid, email.as_deref(), display_name.as_deref(), Some(&account.slug), false)
                {
                    changed = true;
                }
                if !still_missing(self) {
                    return changed;
                }
            }
        }
        // 2. Switch's own settings backups: `<data>/settings-backups/<stamp>-<slug>-claude.json`.
        let settings_dir = roots.config_file().with_file_name("settings-backups");
        let slugs: HashSet<&str> = accounts.iter().map(|a| a.slug.as_str()).collect();
        for path in backup_files(&settings_dir, |name| name.ends_with("-claude.json")) {
            let slug = path.file_name().and_then(|n| n.to_str()).and_then(|n| settings_backup_slug(n, &slugs));
            if let Some((uuid, email, display_name)) = read_oauth_identity(&path)
                && wanted_uuids.contains(uuid.as_str())
                && self.remember_inner(&uuid, email.as_deref(), display_name.as_deref(), slug, false)
            {
                changed = true;
            }
            if !still_missing(self) {
                return changed;
            }
        }
        changed
    }
}

fn settings_backup_slug<'a>(filename: &'a str, known_slugs: &HashSet<&str>) -> Option<&'a str> {
    let rest = filename.strip_suffix("-claude.json")?;
    let (_, slug) = rest.split_once('-')?;
    known_slugs.contains(slug).then_some(slug)
}

/// Lists matching regular files in `dir`, newest name first, capped at [`BACKUP_SCAN_LIMIT`].
fn backup_files(dir: &Path, matches: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(String, PathBuf)> = read
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            matches(&name).then(|| (name, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.truncate(BACKUP_SCAN_LIMIT);
    files.into_iter().map(|(_, p)| p).collect()
}

/// Reads only the non-secret `oauthAccount` (`accountUuid`, `emailAddress`, `displayName`) block
/// from a `.claude.json` backup file, bounded by [`super::CLAUDE_JSON_LIMIT`].
fn read_oauth_identity(path: &Path) -> Option<(String, Option<String>, Option<String>)> {
    #[derive(serde::Deserialize)]
    struct OauthProjection {
        #[serde(rename = "accountUuid", default)]
        account_uuid: Option<String>,
        #[serde(rename = "emailAddress", default)]
        email_address: Option<String>,
        #[serde(rename = "displayName", default)]
        display_name: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Fields {
        #[serde(rename = "oauthAccount", default)]
        oauth: Option<OauthProjection>,
    }
    let file = crate::util::open_regular_file(path).ok()?;
    let limited = file.take(super::CLAUDE_JSON_LIMIT as u64);
    let mut reader = BufReader::new(limited);
    if reader.fill_buf().ok()?.starts_with(&[0xEF, 0xBB, 0xBF]) {
        reader.consume(3);
    }
    let fields: Fields = serde_json::from_reader(reader).ok()?;
    let oauth = fields.oauth?;
    let uuid = clean_opt(oauth.account_uuid.as_deref())?;
    let email = clean_opt(oauth.email_address.as_deref());
    let display_name = clean_opt(oauth.display_name.as_deref());
    Some((uuid, email, display_name))
}

/// Dialog content when a session's `session-owner.accountUuid` matches no current account in Switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerMissing {
    pub title: String,
    pub text: String,
    /// The Switch account slug to offer signing back in.
    pub sign_in_slug: String,
    /// Button label for signing that account in (e.g. `"Sign Main in"`).
    pub sign_in_label: String,
    /// Button label for opening as the fallback account (e.g. `"Open as Work"`).
    pub fallback_label: String,
}

fn short_button_label(prefix: &str, name: &str, suffix: &str, generic: &str) -> String {
    if name.chars().count() <= 16 { format!("{prefix}{name}{suffix}") } else { generic.to_string() }
}

/// Builds the message and button choices when no current Switch account matches `owner_uuid`.
pub fn owner_missing_message(
    owner_uuid: &str,
    known: &KnownLogins,
    accounts: &[Account],
    fallback_slug: &str,
) -> OwnerMissing {
    let entry = known.get(owner_uuid);
    let fallback_account = accounts.iter().find(|a| a.slug == fallback_slug).or_else(|| accounts.first());
    let fallback_name = fallback_account.map_or(fallback_slug, |a| a.name.as_str());

    let remembered_account =
        entry.and_then(|e| e.account.as_deref()).and_then(|slug| accounts.iter().find(|a| a.slug == slug));
    let (sign_in_slug, sign_in_name, remembered) = match remembered_account {
        Some(a) => (a.slug.clone(), a.name.as_str(), true),
        None => (fallback_account.map_or_else(|| fallback_slug.to_string(), |a| a.slug.clone()), fallback_name, false),
    };

    let who = entry.and_then(|e| e.email.as_deref().or(e.display_name.as_deref()));
    let lead = match who {
        Some(addr) => format!("Started as {addr}, which no account in Switch is signed in to."),
        None => "Started by a login that no account in Switch is signed in to.".to_string(),
    };
    let sign_in_phrase =
        if remembered { format!("Sign {sign_in_name} back in") } else { format!("Sign {sign_in_name} in") };
    let text = format!(
        "{lead}\n\n{sign_in_phrase} to resume it directly, open as {fallback_name} \
         (Claude Code will offer to open a copy), or choose another account with Open as\u{2026}."
    );
    OwnerMissing {
        title: "Session belongs to another login".to_string(),
        text,
        sign_in_slug,
        sign_in_label: short_button_label("Sign ", sign_in_name, " in", "Sign in"),
        fallback_label: short_button_label("Open as ", fallback_name, "", "Open as other"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};

    #[test]
    fn duplicate_logins_detects_same_uuid_and_tolerates_missing_or_broken_files() {
        let t = TempDir::new("acc-dup-login");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("broken", "Broken"), ("empty", "Empty")]);
        let [main, work, broken, empty] = config.accounts.as_slice() else { panic!("expected four accounts") };

        // Main and Work share the same login UUID.
        put(&main.cli_dir.join(".credentials.json"), "not-read");
        put(
            &super::super::claude_json(&roots, main),
            r#"{"oauthAccount":{"accountUuid":"u-shared","emailAddress":"user@example.com","displayName":"User"}}"#,
        );
        put(&work.cli_dir.join(".credentials.json"), "not-read");
        put(
            &super::super::claude_json(&roots, work),
            r#"{"oauthAccount":{"accountUuid":"u-shared","emailAddress":"user@example.com"}}"#,
        );
        // Broken has invalid JSON.
        put(&broken.cli_dir.join(".credentials.json"), "not-read");
        put(&super::super::claude_json(&roots, broken), "{broken json");
        // Empty has valid JSON without oauthAccount.
        put(&empty.cli_dir.join(".credentials.json"), "not-read");
        put(&super::super::claude_json(&roots, empty), r#"{"verbose":true}"#);

        let dups = duplicate_logins(&roots, &config.accounts);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].uuid, "u-shared");
        assert_eq!(dups[0].email.as_deref(), Some("user@example.com"));
        assert_eq!(
            dups[0].accounts,
            vec![
                DuplicateAccount { slug: "main".into(), name: "Main".into() },
                DuplicateAccount { slug: "work".into(), name: "Work".into() },
            ]
        );
        assert_eq!(dups[0].summary(), "Main and Work are signed in to the same login (user@example.com).");
        assert_eq!(dups[0].dropdown_note("main"), "same login as Work (user@example.com)");
        assert_eq!(dups[0].dropdown_note("work"), "same login as Main (user@example.com)");

        // Once Work signs in as a different login, no duplicates remain.
        put(
            &super::super::claude_json(&roots, work),
            r#"{"oauthAccount":{"accountUuid":"u-work","emailAddress":"other@example.com"}}"#,
        );
        assert!(duplicate_logins(&roots, &config.accounts).is_empty());
    }

    #[test]
    fn duplicate_logins_ignores_signed_out_account_even_if_claude_json_keeps_old_oauth() {
        let t = TempDir::new("acc-dup-signed-out");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let [main, work] = config.accounts.as_slice() else { panic!("expected two accounts") };
        put(&main.cli_dir.join(".credentials.json"), "not-read");
        put(&super::super::claude_json(&roots, main), r#"{"oauthAccount":{"accountUuid":"u-shared"}}"#);
        // Work has no `.credentials.json` (signed out).
        put(&super::super::claude_json(&roots, work), r#"{"oauthAccount":{"accountUuid":"u-shared"}}"#);
        assert!(duplicate_logins(&roots, &config.accounts).is_empty());
    }

    #[test]
    fn known_logins_persists_uuid_to_address_and_reads_backups() {
        let t = TempDir::new("acc-known-logins");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let [main, _work] = config.accounts.as_slice() else { panic!("expected two accounts") };

        // Missing file loads empty.
        let mut known = KnownLogins::load(&roots);
        assert!(known.logins.is_empty());

        // Remembering a live status persists across load.
        let status = AccountStatus {
            cli_logged_in: true,
            account_uuid: Some("u-main".into()),
            email: Some("first@example.com".into()),
            display_name: Some("First".into()),
            ..AccountStatus::default()
        };
        assert!(known.remember_status("main", &status));
        assert!(!known.remember_status("main", &status), "second identical remember is a no-op");
        known.save(&roots).unwrap();

        let mut loaded = KnownLogins::load(&roots);
        assert_eq!(loaded.get("u-main").and_then(|e| e.email.as_deref()), Some("first@example.com"));
        assert_eq!(loaded.get("u-main").and_then(|e| e.account.as_deref()), Some("main"));

        // Learn from `<cli_dir>/backups/.claude.json.backup.*` and Switch's `settings-backups/*-claude.json`.
        put(
            &main.cli_dir.join("backups").join(".claude.json.backup.1700000000000"),
            r#"{"oauthAccount":{"accountUuid":"u-old-main","emailAddress":"old-main@example.com"}}"#,
        );
        put(&main.cli_dir.join("backups").join(".claude.json.backup.1700000000001"), "{broken");
        put(
            &roots.config_file().with_file_name("settings-backups").join("1700000000000-work-claude.json"),
            r#"{"oauthAccount":{"accountUuid":"u-old-work","emailAddress":"old-work@example.com"}}"#,
        );
        let wanted: HashSet<&str> = ["u-old-main", "u-old-work", "u-unknown"].into_iter().collect();
        assert!(loaded.learn_from_backups(&roots, &config.accounts, &wanted));
        assert_eq!(loaded.get("u-old-main").and_then(|e| e.email.as_deref()), Some("old-main@example.com"));
        assert_eq!(loaded.get("u-old-main").and_then(|e| e.account.as_deref()), Some("main"));
        assert_eq!(loaded.get("u-old-work").and_then(|e| e.email.as_deref()), Some("old-work@example.com"));
        assert_eq!(loaded.get("u-old-work").and_then(|e| e.account.as_deref()), Some("work"));
        assert_eq!(loaded.get("u-unknown"), None);

        // Broken memory file is tolerated and loads empty.
        put(&known_logins_path(&roots), "{not valid json");
        assert!(KnownLogins::load(&roots).logins.is_empty());
    }

    #[test]
    fn owner_missing_message_names_email_and_offers_the_right_account() {
        let t = TempDir::new("acc-owner-msg");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let mut known = KnownLogins::default();
        known.remember("u-old", Some("user@example.com"), Some("User"), Some("main"));
        known.remember("u-name-only", None, Some("Jane"), Some("gone"));

        // Known email + remembered Switch account ("main"), even when fallback is "work".
        let msg = owner_missing_message("u-old", &known, &config.accounts, "work");
        assert!(msg.text.contains("Started as user@example.com, which no account in Switch is signed in to."));
        assert!(msg.text.contains("Sign Main back in"));
        assert!(msg.text.contains("open as Work"));
        assert!(msg.text.contains("Open as\u{2026}"));
        assert_eq!(msg.sign_in_slug, "main");
        assert_eq!(msg.sign_in_label, "Sign Main in");
        assert_eq!(msg.fallback_label, "Open as Work");

        // Display name only, and its remembered account was removed: falls back to fallback account.
        let msg = owner_missing_message("u-name-only", &known, &config.accounts, "work");
        assert!(msg.text.contains("Started as Jane, which no account in Switch is signed in to."));
        assert!(msg.text.contains("Sign Work in"));
        assert_eq!(msg.sign_in_slug, "work");

        // Completely unknown UUID: falls back cleanly without a bare UUID or email.
        let msg = owner_missing_message("u-never-seen", &known, &config.accounts, "main");
        assert!(msg.text.contains("Started by a login that no account in Switch is signed in to."));
        assert!(msg.text.contains("Sign Main in"));
        assert_eq!(msg.sign_in_slug, "main");
        assert_eq!(msg.fallback_label, "Open as Main");
    }

    #[test]
    fn backup_discovery_imports_only_wanted_uuids_and_never_overwrites_live_fields() {
        let t = TempDir::new("acc-backup-no-overwrite");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let main = &config.accounts[0];

        let mut known = KnownLogins::default();
        // Live identity for u-live (newer email & display name).
        known.remember("u-live", Some("new@example.com"), Some("New Name"), Some("main"));
        // Partial identity for u-partial (display name already known, email missing).
        known.remember("u-partial", None, Some("Live Partial Name"), Some("main"));

        // Backup containing an older email/displayName for u-live, an unrelated u-unwanted, and u-partial.
        put(
            &main.cli_dir.join("backups").join(".claude.json.backup.1700000000001"),
            r#"{"oauthAccount":{"accountUuid":"u-live","emailAddress":"old@example.com","displayName":"Old Name","extraSecret":"ignored"}}"#,
        );
        put(
            &main.cli_dir.join("backups").join(".claude.json.backup.1700000000002"),
            r#"{"oauthAccount":{"accountUuid":"u-unwanted","emailAddress":"stray@example.com","displayName":"Stray"}}"#,
        );
        put(
            &main.cli_dir.join("backups").join(".claude.json.backup.1700000000003"),
            r#"{"oauthAccount":{"accountUuid":"u-partial","emailAddress":"filled@example.com","displayName":"Old Partial Name"}}"#,
        );

        let wanted: HashSet<&str> = ["u-partial", "u-missing"].into_iter().collect();
        assert!(known.learn_from_backups(&roots, &config.accounts, &wanted));

        // Live account is untouched.
        let live = known.get("u-live").unwrap();
        assert_eq!(live.email.as_deref(), Some("new@example.com"));
        assert_eq!(live.display_name.as_deref(), Some("New Name"));

        // Unrequested UUID in backup was not imported.
        assert_eq!(known.get("u-unwanted"), None);

        // Wanted partial UUID had only its missing email filled; live display name won.
        let partial = known.get("u-partial").unwrap();
        assert_eq!(partial.email.as_deref(), Some("filled@example.com"));
        assert_eq!(partial.display_name.as_deref(), Some("Live Partial Name"));
    }
}
