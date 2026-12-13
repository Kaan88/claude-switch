//! The accounts: what the files say about each login, and adding, renaming and removing one.

use crate::util::{io_refusal, str_field};
use crate::{Account, AccountStatus, Config, Refusal, Roots, WorkersUse};
use std::path::PathBuf;

/// The colours given to accounts in order of adding; the first is the first account's.
pub(crate) const COLORS: [[u8; 3]; 8] = [
    [217, 119, 87],
    [74, 144, 226],
    [80, 167, 110],
    [155, 107, 196],
    [224, 169, 59],
    [64, 170, 170],
    [204, 87, 135],
    [130, 130, 140],
];

/// The `.claude.json` of an account: `<home>/.claude.json` for the first account, `<cli_dir>/.claude.json`
/// for any other.
pub fn claude_json(roots: &Roots, account: &Account) -> PathBuf {
    if account.primary { roots.home.join(".claude.json") } else { account.cli_dir.join(".claude.json") }
}

/// Whether Claude Code trusts `folder` for the account: its `.claude.json` has
/// `hasTrustDialogAccepted` for the folder or a folder above it (keys are absolute paths with
/// `/`; seen: 2.1.333). `None` when the file cannot be read. Read only: Switch never writes the
/// trust record. `-p` skips the trust dialog and runs a folder's project hooks and MCP servers
/// (docs/JSON-MODE.md, Stage 0), so a stream tab starts only in a trusted folder.
pub fn folder_trusted(roots: &Roots, account: &Account, folder: &std::path::Path) -> Option<bool> {
    let bytes = crate::read_bounded(&claude_json(roots, account), CLAUDE_JSON_LIMIT).ok()?;
    let json = crate::settings_sync::parse_object(&bytes)?;
    let projects = json.get("projects")?.as_object()?;
    let key = crate::config::path_key;
    let trusted: Vec<String> = projects
        .iter()
        .filter(|(_, v)| v.get("hasTrustDialogAccepted").and_then(serde_json::Value::as_bool) == Some(true))
        .map(|(k, _)| key(k))
        .collect();
    Some(folder.ancestors().any(|p| trusted.contains(&key(&p.to_string_lossy()))))
}

/// Whether the CLI folder has a saved login: `.credentials.json` in it, or on macOS, where Claude
/// Code keeps the login in the Keychain, the folder's Keychain item. Never reads the secret. A
/// Keychain that cannot be asked (locked, denied) counts as holding a login: Switch could not check,
/// and "not signed in" would be a claim it cannot make; reading usage then says what is wrong.
pub fn has_saved_login(roots: &Roots, cli_dir: &std::path::Path) -> bool {
    if cli_dir.join(".credentials.json").exists() {
        return true;
    }
    #[cfg(target_os = "macos")]
    return assume_login(crate::keychain::has_login(&crate::keychain::service(cli_dir, &roots.primary_cli_dir())));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = roots;
        false
    }
}

/// A Keychain answer as "has a login": an unknown answer is not a sign-out.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn assume_login(keychain: Result<bool, crate::keychain::ReadError>) -> bool {
    keychain.unwrap_or(true)
}

/// Cap for reading a changed `.claude.json` on the window thread (same limit as `cc_status`).
const CLAUDE_JSON_LIMIT: usize = 4 * crate::APP_FILE_LIMIT;

/// Result of checking an account's live `oauthAccount.accountUuid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveUuid {
    /// Verified from a matching cached `.claude.json` stamp or a fresh bounded read.
    Known(Option<String>),
    /// `.claude.json` changed since the last scan and exceeds the window thread's read cap.
    TooLarge,
}

fn parse_oauth_object(bytes: &[u8]) -> Option<serde_json::Value> {
    #[derive(serde::Deserialize)]
    struct Root {
        #[serde(rename = "oauthAccount", default)]
        oauth: Option<serde_json::Value>,
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let root: Root = serde_json::from_slice(bytes).ok()?;
    root.oauth.filter(serde_json::Value::is_object)
}

fn parse_live_login(bytes: &[u8]) -> (bool, LiveUuid) {
    #[derive(serde::Deserialize)]
    struct Root {
        #[serde(rename = "oauthAccount", default)]
        oauth: Option<OAuth>,
    }
    #[derive(serde::Deserialize)]
    struct OAuth {
        #[serde(rename = "accountUuid", default)]
        uuid: Option<serde_json::Value>,
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let Some(oauth) = serde_json::from_slice::<Root>(bytes).ok().and_then(|root| root.oauth) else {
        return (false, LiveUuid::Known(None));
    };
    let uuid = oauth.uuid.as_ref().and_then(serde_json::Value::as_str).filter(|s| !s.is_empty());
    (true, LiveUuid::Known(uuid.map(str::to_owned)))
}

/// The account's CLI `oauthAccount.accountUuid`, when it has a saved login. Never opens
/// `.credentials.json`; reads `.claude.json` up to [`CLAUDE_JSON_LIMIT`] and deserializes only
/// `oauthAccount.accountUuid`, skipping all other fields.
pub fn account_uuid(roots: &Roots, account: &Account) -> Option<String> {
    match live_account_uuid(roots, account, None, None) {
        LiveUuid::Known(uuid) => uuid,
        LiveUuid::TooLarge => None,
    }
}

/// Checks an account's live `oauthAccount.accountUuid`. When `.claude.json` still matches
/// `cached_stamp` (from the background scan), returns `cached_uuid` without reading the file —
/// keeping the read off the window thread in the usual case and supporting files over the cap.
/// Re-reads up to [`CLAUDE_JSON_LIMIT`] only when the stamp changed, returning
/// [`LiveUuid::TooLarge`] if the changed file exceeds the cap. Never opens `.credentials.json`.
pub fn live_account_uuid(
    roots: &Roots,
    account: &Account,
    cached_stamp: Option<crate::sessions::Stamp>,
    cached_uuid: Option<&str>,
) -> LiveUuid {
    live_account_uuid_with_limit(roots, account, cached_stamp, cached_uuid, CLAUDE_JSON_LIMIT)
}

fn live_account_uuid_with_limit(
    roots: &Roots,
    account: &Account,
    cached_stamp: Option<crate::sessions::Stamp>,
    cached_uuid: Option<&str>,
    limit: usize,
) -> LiveUuid {
    live_login_with_limit(roots, account, cached_stamp, (false, cached_uuid), limit).1
}

pub(crate) fn live_login(
    roots: &Roots,
    account: &Account,
    cached: Option<(crate::sessions::Stamp, &AccountStatus)>,
) -> (bool, LiveUuid) {
    let status = cached.map(|(_, s)| (s.cli_logged_in, s.account_uuid.as_deref())).unwrap_or_default();
    live_login_with_limit(roots, account, cached.map(|(stamp, _)| stamp), status, CLAUDE_JSON_LIMIT)
}

fn live_login_with_limit(
    roots: &Roots,
    account: &Account,
    cached_stamp: Option<crate::sessions::Stamp>,
    (cached_login, cached_uuid): (bool, Option<&str>),
    limit: usize,
) -> (bool, LiveUuid) {
    let no_login = (false, LiveUuid::Known(None));
    if !has_saved_login(roots, &account.cli_dir) {
        return no_login;
    }
    let path = claude_json(roots, account);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return no_login;
    };
    let stamp = crate::sessions::Stamp::read_file(&file);
    if let (Some(now), Some(prev)) = (stamp, cached_stamp)
        && now == prev
    {
        return (cached_login, LiveUuid::Known(cached_uuid.map(str::to_owned)));
    }
    if stamp.is_some_and(|s| s.size() > limit as u64) {
        return (false, LiveUuid::TooLarge);
    }
    let mut bytes = Vec::new();
    let max = (limit as u64).saturating_add(1);
    if std::io::Read::read_to_end(&mut std::io::Read::take(&mut file, max), &mut bytes).is_err() {
        return no_login;
    }
    if bytes.len() > limit {
        return (false, LiveUuid::TooLarge);
    }
    parse_live_login(&bytes)
}

/// What the files say about the account's login, together with the verified `.claude.json` stamp
/// read on the same handle (for caching [`live_account_uuid`] across scans). Never fails and
/// never opens `.credentials.json`; only asks whether it exists.
pub fn status_with_stamp(roots: &Roots, account: &Account) -> (AccountStatus, Option<crate::sessions::Stamp>) {
    let desktop = &account.desktop_dir;
    let desktop_used = desktop.join("claude-code-sessions").is_dir() || desktop.join("Local State").is_file();
    let mut status = AccountStatus { desktop_used, ..AccountStatus::default() };
    if !has_saved_login(roots, &account.cli_dir) {
        return (status, None);
    }
    let Ok(mut file) = std::fs::File::open(claude_json(roots, account)) else { return (status, None) };
    let before = crate::sessions::Stamp::read_file(&file);
    let mut bytes = Vec::new();
    if std::io::Read::read_to_end(&mut file, &mut bytes).is_err() {
        return (status, None);
    }
    let after = crate::sessions::Stamp::read_file(&file);
    let stamp = before.filter(|b| after == Some(*b));
    let Some(oauth) = parse_oauth_object(&bytes) else { return (status, stamp) };
    let field = |k: &str| str_field(&oauth, k).map(str::to_string);
    status.cli_logged_in = true;
    status.account_uuid = field("accountUuid");
    status.email = field("emailAddress");
    status.display_name = field("displayName");
    status.organization = field("organizationName");
    status.plan = field("planDisplayName");
    (status, stamp)
}

/// What the files say about the account's login. Never fails: whatever cannot be read is `false`/`None`.
/// Never opens `.credentials.json`; only asks whether it exists.
pub fn status(roots: &Roots, account: &Account) -> AccountStatus {
    status_with_stamp(roots, account).0
}

/// The longest a slug is before a number is appended, well inside what the settings file accepts.
const SLUG_BASE_MAX: usize = 48;

/// A slug for a new account's name: lower-case ASCII letters and digits, other runs become one `-`,
/// cut to 48 characters, trimmed, `"account"` when nothing is left, and `-2`, `-3`… appended until it
/// is not in `taken`.
pub fn slug_for(name: &str, taken: &[&str]) -> String {
    let mut base = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    // Only ASCII is in `base`, so any length is a character boundary.
    base.truncate(SLUG_BASE_MAX);
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() {
        base = "account".into();
    }
    if !taken.contains(&base.as_str()) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|s| !taken.contains(&s.as_str())).unwrap_or(base)
}

/// The names of the folders directly under the accounts folder, in lower case (the file system does
/// not tell cases apart). A removed account's folder is one of them and still holds its login.
fn account_folders(roots: &Roots) -> Result<Vec<String>, Refusal> {
    let dir = roots.accounts_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_refusal("read the folder", &dir, &e)),
    };
    Ok(entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect())
}

/// The checks [`add`] makes on a name before anything is made, for asking questions first.
pub fn check_name(name: &str) -> Result<(), Refusal> {
    if name.trim().is_empty() {
        return Err(Refusal::Invalid("An account needs a name.".into()));
    }
    Ok(())
}

/// Adds an account: makes its slug (one that no account and no folder under `<accounts_dir>` has, so
/// a removed account's login is never picked up again), picks the next colour of a fixed list, creates
/// `<accounts_dir>/<slug>/cli` and `…/desktop`, sets up the shared links ([`crate::share::apply`]) and
/// pushes it onto `config.accounts`. Does not save the config. An empty name is [`Refusal::Invalid`].
pub fn add(roots: &Roots, config: &mut Config, name: &str) -> Result<Account, Refusal> {
    add_sharing(roots, config, name, true)
}

/// As [`add`], with the owner's answer to "share with the first account?": with `share` false the
/// account is kept separate ([`crate::settings_sync::Share::set_separate`]): nothing is linked and
/// its settings are never synced, until the owner changes it in Accounts.
pub fn add_sharing(roots: &Roots, config: &mut Config, name: &str, share: bool) -> Result<Account, Refusal> {
    add_with_claim(roots, config, name, share, |path| std::fs::create_dir(path))
}

fn add_with_claim(
    roots: &Roots,
    config: &mut Config,
    name: &str,
    share: bool,
    claim: impl Fn(&std::path::Path) -> std::io::Result<()>,
) -> Result<Account, Refusal> {
    check_name(name)?;
    let name = name.trim();
    let folders = account_folders(roots)?;
    let taken: Vec<&str> = config
        .accounts
        .iter()
        .map(|a| a.slug.as_str())
        .chain(folders.iter().map(String::as_str))
        .chain(["main"])
        .collect();
    let parent = roots.accounts_dir();
    std::fs::create_dir_all(&parent).map_err(|e| io_refusal("create the folder", &parent, &e))?;
    let mut collisions: Vec<String> = Vec::new();
    let (slug, base) = loop {
        let unavailable: Vec<_> = taken.iter().copied().chain(collisions.iter().map(String::as_str)).collect();
        let slug = slug_for(name, &unavailable);
        let base = parent.join(&slug);
        match claim(&base) {
            Ok(()) => break (slug, base),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => collisions.push(slug),
            Err(e) => return Err(io_refusal("claim the folder", &base, &e)),
        }
    };
    let account = Account {
        slug,
        name: name.to_string(),
        color: COLORS[config.accounts.len() % COLORS.len()],
        primary: false,
        cli_dir: base.join("cli"),
        desktop_dir: base.join("desktop"),
    };
    for dir in [&account.cli_dir, &account.desktop_dir] {
        std::fs::create_dir(dir).map_err(|e| io_refusal("create the folder", dir, &e))?;
    }
    if share {
        config.settings_share.set_separate(&account.slug, false);
        // A link that cannot be made now is tried again before every launch; it does not stop the add.
        let _ = crate::share::apply(roots, &account);
    } else {
        config.settings_share.set_separate(&account.slug, true);
        // Its own settings get the updater key when Switch manages updates (review M2); a file
        // that cannot be written does not stop the add, and the Updates screen says "Off in n of m".
        let before = crate::settings_sync::updater::state(config);
        let _ = crate::settings_sync::updater::follow_for_new(roots, &before, &account);
    }
    config.accounts.push(account.clone());
    Ok(account)
}

/// Changes what an account is called (never its slug). An empty name is [`Refusal::Invalid`].
pub fn rename(config: &mut Config, slug: &str, name: &str) -> Result<(), Refusal> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Refusal::Invalid("An account needs a name.".into()));
    }
    let account =
        config.accounts.iter_mut().find(|a| a.slug == slug).ok_or_else(|| Refusal::NoSuchAccount(slug.to_string()))?;
    account.name = name.to_string();
    Ok(())
}

/// Takes an account off the list. Its folders, and so its logins, stay on disk untouched. The first
/// account cannot be removed ([`Refusal::Invalid`]). `config.current` and `config.workers` fall back
/// to the first account / `Same` when they named it.
pub fn remove(config: &mut Config, slug: &str) -> Result<(), Refusal> {
    let index =
        config.accounts.iter().position(|a| a.slug == slug).ok_or_else(|| Refusal::NoSuchAccount(slug.to_string()))?;
    if config.accounts[index].primary {
        return Err(Refusal::Invalid("The first account cannot be removed.".into()));
    }
    config.accounts.remove(index);
    if config.current == slug {
        config.current = config.accounts.first().map_or_else(|| "main".to_string(), |a| a.slug.clone());
    }
    // A later account given the same slug must not inherit these choices.
    config.settings_share.separate.retain(|s| s != slug);
    config.settings_share.off.retain(|s| s != slug);
    if config.workers == WorkersUse::Account(slug.to_string()) {
        config.workers = WorkersUse::Same;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, log_in, put};

    #[test]
    fn a_keychain_that_cannot_be_asked_is_not_a_sign_out() {
        use crate::keychain::{ReadError, outcome};
        assert!(assume_login(outcome(Some(0))));
        assert!(!assume_login(outcome(Some(44))));
        assert!(assume_login(outcome(Some(36))));
        assert!(assume_login(outcome(None)));
        assert!(assume_login(Err(ReadError::NotRun)));
    }

    #[test]
    fn slugs_are_lower_case_with_single_dashes() {
        assert_eq!(slug_for("  Work Account!! 2 ", &[]), "work-account-2");
        assert_eq!(slug_for("Été", &[]), "t");
        assert_eq!(slug_for("***", &[]), "account");
        assert_eq!(slug_for("--a--b--", &[]), "a-b");
    }

    #[test]
    fn a_taken_slug_gets_a_number() {
        assert_eq!(slug_for("Work", &["work"]), "work-2");
        assert_eq!(slug_for("Work", &["work", "work-2"]), "work-3");
        assert_eq!(slug_for("Main", &["main"]), "main-2");
    }

    #[test]
    fn a_long_name_gives_a_slug_the_settings_file_keeps() {
        let long = "a".repeat(100);
        assert_eq!(slug_for(&long, &[]), "a".repeat(48));
        assert_eq!(slug_for(&long, &[&"a".repeat(48)]), format!("{}-2", "a".repeat(48)));
        let cut_at_a_dash = format!("{} tail", "b".repeat(47));
        assert_eq!(slug_for(&cut_at_a_dash, &[]), "b".repeat(47));
        let t = TempDir::new("acc-long");
        let roots = t.roots();
        let mut config = crate::config::load(&roots);
        add(&roots, &mut config, &long).unwrap();
        add(&roots, &mut config, &long).unwrap();
        crate::config::save(&roots, &config).unwrap();
        assert_eq!(crate::config::load(&roots).accounts, config.accounts);
    }

    #[test]
    fn a_removed_accounts_name_gets_a_fresh_folder() {
        let t = TempDir::new("acc-again");
        let roots = t.roots();
        let mut config = crate::config::load(&roots);
        let old = add(&roots, &mut config, "Work").unwrap();
        log_in(&roots, &old);
        remove(&mut config, "work").unwrap();
        let new = add(&roots, &mut config, "Work").unwrap();
        assert_eq!(new.slug, "work-2");
        assert!(!status(&roots, &new).cli_logged_in);
        assert!(status(&roots, &old).cli_logged_in, "the old login stays where it was");
        std::fs::create_dir_all(roots.accounts_dir().join("Home")).unwrap();
        assert_eq!(add(&roots, &mut config, "home").unwrap().slug, "home-2");
    }

    #[test]
    fn the_first_account_has_its_claude_json_beside_the_folder() {
        let t = TempDir::new("acc-json");
        let roots = t.roots();
        let config = crate::config::load(&roots);
        assert_eq!(claude_json(&roots, &config.accounts[0]), roots.home.join(".claude.json"));
        let other = crate::util::testing::further(&roots, "work", "Work");
        assert_eq!(claude_json(&roots, &other), other.cli_dir.join(".claude.json"));
    }

    #[test]
    fn a_folder_is_trusted_when_it_or_a_folder_above_it_was_accepted() {
        use crate::util::testing::native;
        let t = TempDir::new("acc-trust");
        let roots = t.roots();
        let config = crate::config::load(&roots);
        let main = &config.accounts[0];
        let at = |p: &str| folder_trusted(&roots, main, std::path::Path::new(&native(p)));
        assert_eq!(at(r"C:\work"), None, "no file: unknown");
        let projects = serde_json::json!({"projects": {
            native("C:/Work/repo"): {"hasTrustDialogAccepted": true},
            native("C:/other"): {"hasTrustDialogAccepted": false},
        }});
        put(&roots.home.join(".claude.json"), &projects.to_string());
        assert_eq!(at(r"C:\Work\repo"), Some(true));
        assert_eq!(at(r"C:\Work\repo\sub"), Some(true));
        assert_eq!(at(r"C:\other"), Some(false));
        assert_eq!(at(r"C:\Work"), Some(false));
        // Another spelling's case is the same folder on Windows and macOS, another one on Linux.
        assert_eq!(at(r"C:\work\repo"), Some(!cfg!(target_os = "linux")));
    }

    #[test]
    fn folder_trust_asks_when_the_profile_is_too_large_for_the_window() {
        use std::io::Read as _;
        let t = TempDir::new("acc-trust-limit");
        let roots = t.roots();
        let main = crate::config::load(&roots).accounts.remove(0);
        let folder = roots.home.join("project");
        let path = claude_json(&roots, &main);
        put(
            &path,
            &serde_json::json!({"projects": {folder.to_str().unwrap(): {"hasTrustDialogAccepted": true}}}).to_string(),
        );
        assert_eq!(folder_trusted(&roots, &main, &folder), Some(true));
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        // Trailing JSON whitespace leaves the trust entry valid.
        std::io::copy(&mut std::io::repeat(b' ').take(CLAUDE_JSON_LIMIT as u64), &mut file).unwrap();
        drop(file);
        assert_eq!(folder_trusted(&roots, &main, &folder), None);
    }

    #[test]
    fn a_login_needs_both_the_credentials_file_and_the_oauth_account() {
        let t = TempDir::new("acc-status");
        let roots = t.roots();
        let main = crate::config::load(&roots).accounts.remove(0);
        assert_eq!(status(&roots, &main), AccountStatus::default());
        put(&roots.home.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"u-1"}}"#);
        assert!(!status(&roots, &main).cli_logged_in, "no credentials file yet");
        log_in(&roots, &main);
        let s = status(&roots, &main);
        assert!(s.cli_logged_in);
        assert_eq!(s.account_uuid.as_deref(), Some("u-1"));
        assert_eq!(s.display_name.as_deref(), Some("A"));
        assert!(s.email.is_some());
        assert!(!s.desktop_used);
        put(&roots.primary_desktop_dir().join("Local State"), "{}");
        assert!(status(&roots, &main).desktop_used);
    }

    #[test]
    fn further_account_status_reads_only_its_own_login_record() {
        let t = TempDir::new("acc-separate-status");
        let roots = t.roots();
        let config = crate::util::testing::config_with(&roots, &[("work", "Work")]);
        let [main, work] = config.accounts.as_slice() else { panic!("expected two accounts") };
        log_in(&roots, main);
        put(&work.cli_dir.join(".credentials.json"), "{}");
        assert!(!status(&roots, work).cli_logged_in, "it must not fall back to the primary login");
        put(&work.cli_dir.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"different","displayName":"Work"}}"#);
        assert_eq!(status(&roots, work).account_uuid.as_deref(), Some("different"));
        assert_eq!(status(&roots, work).display_name.as_deref(), Some("Work"));
        assert_eq!(status(&roots, main).account_uuid.as_deref(), Some("u-1"));
    }

    #[test]
    fn a_damaged_claude_json_is_not_a_login() {
        let t = TempDir::new("acc-damaged");
        let roots = t.roots();
        let main = crate::config::load(&roots).accounts.remove(0);
        put(&main.cli_dir.join(".credentials.json"), "{}");
        put(&roots.home.join(".claude.json"), "{not json");
        assert!(!status(&roots, &main).cli_logged_in);
    }

    #[test]
    fn account_uuid_tracks_live_login_without_reading_credentials() {
        let t = TempDir::new("acc-uuid-live");
        let roots = t.roots();
        let main = crate::config::load(&roots).accounts.remove(0);
        assert_eq!(account_uuid(&roots, &main), None);
        put(&roots.home.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"u-1"}}"#);
        assert_eq!(account_uuid(&roots, &main), None, "no saved login yet");
        // Unparseable credentials file proves it is never opened, only checked for existence.
        put(&main.cli_dir.join(".credentials.json"), "not json");
        assert_eq!(account_uuid(&roots, &main).as_deref(), Some("u-1"));
        put(&roots.home.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"u-2"}}"#);
        assert_eq!(account_uuid(&roots, &main).as_deref(), Some("u-2"));
        // UTF-8 BOM and unrelated large keys are skipped; oversized changed files past the cap return TooLarge.
        let with_bom =
            format!("\u{feff}{{\"extra\":\"{}\",\"oauthAccount\":{{\"accountUuid\":\"u-3\"}}}}", "x".repeat(4096));
        put(&roots.home.join(".claude.json"), &with_bom);
        assert_eq!(account_uuid(&roots, &main).as_deref(), Some("u-3"));
        let (st, stamp) = status_with_stamp(&roots, &main);
        assert_eq!(st.account_uuid.as_deref(), Some("u-3"));
        assert!(stamp.is_some());
        // Unchanged stamp returns the cached uuid without re-reading even when the file exceeds the cap.
        assert_eq!(
            live_account_uuid_with_limit(&roots, &main, stamp, st.account_uuid.as_deref(), 1024),
            LiveUuid::Known(Some("u-3".into()))
        );
        // Once the file changes and exceeds the cap, live check reports TooLarge rather than silently returning None.
        let bigger =
            format!("\u{feff}{{\"extra\":\"{}\",\"oauthAccount\":{{\"accountUuid\":\"u-4\"}}}}", "y".repeat(5000));
        put(&roots.home.join(".claude.json"), &bigger);
        assert_eq!(
            live_account_uuid_with_limit(&roots, &main, stamp, st.account_uuid.as_deref(), 1024),
            LiveUuid::TooLarge
        );
        std::fs::remove_file(main.cli_dir.join(".credentials.json")).unwrap();
        assert_eq!(account_uuid(&roots, &main), None, "signed out");
    }

    #[test]
    fn adding_an_account_makes_its_folders_and_links() {
        let t = TempDir::new("acc-add");
        let roots = t.roots();
        std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
        let mut config = crate::config::load(&roots);
        assert!(add(&roots, &mut config, "  ").is_err());
        let a = add(&roots, &mut config, "Work").unwrap();
        let b = add(&roots, &mut config, "Work").unwrap();
        assert_eq!((a.slug.as_str(), b.slug.as_str()), ("work", "work-2"));
        assert_ne!(a.color, b.color);
        assert!(a.cli_dir.is_dir() && a.desktop_dir.is_dir());
        assert_eq!(a.cli_dir, roots.accounts_dir().join("work").join("cli"));
        assert_eq!(config.accounts.len(), 3);
        let projects = crate::share::status(&roots, &a).into_iter().find(|s| s.name == "projects").unwrap();
        assert_eq!(projects.state, crate::share::LinkState::Linked);
    }

    #[test]
    fn an_account_kept_separate_gets_the_updater_key_when_switch_manages_updates() {
        let t = TempDir::new("acc-separate-updater");
        let roots = t.roots();
        put(&roots.primary_cli_dir().join("settings.json"), r#"{"env":{"DISABLE_AUTOUPDATER":"1"}}"#);
        let mut config = crate::config::load(&roots);
        let a = add_sharing(&roots, &mut config, "Own", false).unwrap();
        let v = crate::util::read_json(&a.cli_dir.join("settings.json")).unwrap();
        assert_eq!(v, serde_json::json!({"env": {"DISABLE_AUTOUPDATER": "1"}}), "only the key");
        assert!(crate::settings_sync::updater::state(&config).all_off());
        // Updates left to Claude Code: nothing is written.
        let t = TempDir::new("acc-separate-updater-on");
        let roots = t.roots();
        put(&roots.primary_cli_dir().join("settings.json"), r#"{"model":"opus"}"#);
        let mut config = crate::config::load(&roots);
        let a = add_sharing(&roots, &mut config, "Own", false).unwrap();
        assert!(!a.cli_dir.join("settings.json").exists());
    }

    #[test]
    fn an_account_kept_separate_gets_no_links_and_no_sync_until_it_shares() {
        let t = TempDir::new("acc-separate");
        let roots = t.roots();
        std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
        put(&roots.primary_cli_dir().join("settings.json"), r#"{"model":"opus"}"#);
        let mut config = crate::config::load(&roots);
        let a = add_sharing(&roots, &mut config, "Own", false).unwrap();
        assert!(config.settings_share.is_separate(&a.slug));
        assert!(!config.settings_share.shares(&a.slug));
        crate::config::save(&roots, &config).unwrap();
        let config = crate::config::load(&roots);
        assert!(config.settings_share.is_separate(&a.slug), "the choice is kept");
        let linked = |config: &Config| {
            crate::share::status(&roots, config.accounts.iter().find(|x| x.slug == a.slug).unwrap())
                .into_iter()
                .any(|s| s.state == crate::share::LinkState::Linked)
        };
        assert!(!linked(&config));
        // A launch neither links nor syncs it.
        crate::launch::new_session(&roots, &config, &a.slug, crate::App::Cli, &roots.home).unwrap();
        let _ = crate::settings_sync::sync(&roots, &config, &config.settings_share);
        assert!(!linked(&config));
        assert!(!a.cli_dir.join("settings.json").exists());
        // Changed in Accounts: it shares again, and the next launch links it.
        let mut config = config;
        config.settings_share.set_separate(&a.slug, false);
        assert!(config.settings_share.shares(&a.slug));
        crate::launch::new_session(&roots, &config, &a.slug, crate::App::Cli, &roots.home).unwrap();
        assert!(linked(&config));
        // Removed, its slug carries no choice to a later account.
        config.settings_share.set_separate(&a.slug, true);
        config.settings_share.off.push(a.slug.clone());
        remove(&mut config, &a.slug).unwrap();
        assert!(config.settings_share.separate.is_empty() && config.settings_share.off.is_empty());
        let share = crate::settings_sync::Share::read(&serde_json::json!({"master": "x", "separate": ["x"]}));
        assert_eq!(share.master, "main", "a separate account is never the master");
        assert!(!share.shares("x"));
    }

    #[test]
    fn account_slug_claim_skips_occupied_entries_not_in_the_folder_listing() {
        let t = TempDir::new("acc-claim");
        let roots = t.roots();
        put(&roots.accounts_dir().join("work"), "existing");
        put(&roots.accounts_dir().join("work-2"), "also existing");
        let mut config = crate::config::load(&roots);
        assert_eq!(add(&roots, &mut config, "Work").unwrap().slug, "work-3");
        assert_eq!(std::fs::read_to_string(roots.accounts_dir().join("work")).unwrap(), "existing");
    }

    #[test]
    fn simultaneous_same_name_adds_cannot_share_a_login_directory() {
        let t = TempDir::new("acc-concurrent-claim");
        let roots = t.roots();
        let barrier = std::sync::Barrier::new(2);
        let add = || {
            let mut config = crate::config::load(&roots);
            add_with_claim(&roots, &mut config, "Work", true, |path| {
                if path.ends_with("work") {
                    barrier.wait();
                }
                std::fs::create_dir(path)
            })
            .unwrap()
        };
        let mut accounts = std::thread::scope(|scope| {
            let a = scope.spawn(add);
            let b = scope.spawn(add);
            [a.join().unwrap(), b.join().unwrap()]
        });
        accounts.sort_by(|a, b| a.slug.cmp(&b.slug));
        assert_eq!(accounts.each_ref().map(|a| a.slug.as_str()), ["work", "work-2"]);
        assert_ne!(accounts[0].cli_dir, accounts[1].cli_dir);
        assert!(accounts.iter().all(|a| a.cli_dir.is_dir()));
    }

    #[test]
    fn renaming_keeps_the_slug() {
        let t = TempDir::new("acc-rename");
        let roots = t.roots();
        let mut config = crate::util::testing::config_with(&roots, &[("work", "Work")]);
        rename(&mut config, "work", " Job ").unwrap();
        assert_eq!((config.accounts[1].slug.as_str(), config.accounts[1].name.as_str()), ("work", "Job"));
        assert!(matches!(rename(&mut config, "work", ""), Err(Refusal::Invalid(_))));
        assert!(matches!(rename(&mut config, "nope", "X"), Err(Refusal::NoSuchAccount(_))));
    }

    #[test]
    fn removing_an_account_leaves_its_folders_and_resets_what_named_it() {
        let t = TempDir::new("acc-remove");
        let roots = t.roots();
        let mut config = crate::config::load(&roots);
        let a = add(&roots, &mut config, "Work").unwrap();
        config.current = "work".into();
        config.workers = WorkersUse::Account("work".into());
        assert!(matches!(remove(&mut config, "main"), Err(Refusal::Invalid(_))));
        remove(&mut config, "work").unwrap();
        assert_eq!(config.accounts.len(), 1);
        assert_eq!(config.current, "main");
        assert_eq!(config.workers, WorkersUse::Same);
        assert!(a.cli_dir.is_dir());
        assert!(matches!(remove(&mut config, "work"), Err(Refusal::NoSuchAccount(_))));
    }
}
