//! This app's own settings file, and the two keys it writes into the bridge's worker list.
//!
//! The settings file looks like this; every key is optional and a wrong one gives its default:
//!
//! ```json
//! {
//!   "accounts": [{"slug": "main", "name": "Main", "color": [217, 119, 87]},
//!                {"slug": "work", "name": "Work", "color": [74, 144, 226]}],
//!   "current": "main",
//!   "workers": "same" | "other" | {"account": "work"},
//!   "embeddedTerminal": true,
//!   "idleTabs": {"trim": true, "sleepMinutes": 0},
//!   "showArchived": false,
//!   "showWorkers": false,
//!   "terminalScheme": "auto",
//!   "terminalDefault": "",
//!   "terminalFontSize": 13,
//!   "windowTheme": "system",
//!   "showUsage": true,
//!   "appearance": {"backdrop":"off", "accentSource":"theme", "reduceMotion":false,
//!                  "cornerRadius":8, "softShadows":true, "cursorBlink":false},
//!   "chat": {"chips": ["model", "effort"], "commands": ["/review", "", ""], "compactChip": "handover",
//!            "answerMenus": true},
//!   "buildFolders": ["D:\\cargo-build", "E:\\cargo-target"]
//! }
//! ```
//!
//! Folders are not stored: they follow from the slug and [`Roots`].

mod chat;
mod coordination;
mod idle_tabs;
mod model_speed;
mod native_agent;
mod native_instructions;
mod native_providers;
mod notifications;
mod remote;
pub use remote::Remote;
mod terminal;
pub mod theme;
mod updates;
pub use chat::{
    ChatEngine, ChatPrefs, OWN_COMMANDS, QUICK_CHIPS, command_line, folder_key, path_key, resolve_trust_dir,
};
pub use coordination::{sync_workers, usage_enabled, usage_permit, usage_permit_until};
pub use idle_tabs::{IdleTabs, SLEEP_CHOICES};
pub use model_speed::{ModelVersion, SpeedTier, SpeedTiers, shown_model, split_version};
pub use native_agent::{
    AllowedMcp, BROWSE_READING, COLD_CHOICES, CommandMatch as NativeCommandMatch, EFFORTS as NATIVE_EFFORTS, Endpoint,
    Format as NativeFormat, GatewayProvider, MAX_PATTERN as MAX_NATIVE_PATTERN, McpServer as NativeMcpServer,
    Model as NativeModel, ModelWindow, NativeAgent, OutsideRule as NativeOutsideRule, Rule as NativeRule,
    RuleKind as NativeRuleKind, SearchKind, SearchProvider, UnlistedWindow, browse_plain, browse_reads, browse_server,
    chatgpt_secret, effort_base, find_browse, is_browse, native_history, opencode_mcp, permission_folder_key,
    project_mcp, search_secret, valid_env,
};
pub use native_instructions::{
    NativeInstructions, UseInstructions, create_instructions, create_skills_folder, native_folder,
};
pub use native_providers::Provider;
pub use notifications::{
    Attention, Notifications, WarningWindow, WarningWindows, claim_warning, load_warning_windows,
    prune_warning_windows, same_warning_window, warning_threshold,
};
pub use terminal::*;
pub use updates::{DEFAULT_UPDATE_BASE, UpdatePrefs, check_base, file_at, is_address};

use crate::accounts::COLORS;
use crate::util::{io_refusal, lock_beside, str_field, write_json};
use crate::{Account, Config, Refusal, Roots, WorkersUse};
use serde_json::{Value, json};

pub const TERMINAL_FONT_MIN: u8 = 9;
pub const TERMINAL_FONT_MAX: u8 = 24;
pub const TERMINAL_FONT_DEFAULT: u8 = 13;

/// Persisted appearance settings, independent of the GUI toolkit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppearancePrefs {
    pub backdrop: String,
    pub accent_source: String,
    pub accent_colour: Option<String>,
    pub corner_radius: u8,
    pub soft_shadows: bool,
    pub reduce_motion: bool,
    pub cursor_blink: bool,
    pub cursor_shape: TerminalCursor,
    pub terminal_opacity: u8,
    pub terminal_background: Option<String>,
    pub terminal_foreground: Option<String>,
    pub terminal_accent: Option<String>,
    /// The palette used when the window is dark, and when it is light: ids the app resolves,
    /// keeping an unknown one (from a newer version) as it was.
    pub dark_theme: String,
    pub light_theme: String,
    pub themes: std::collections::BTreeMap<String, theme::NamedTheme>,
}

impl Default for AppearancePrefs {
    fn default() -> Self {
        Self {
            backdrop: "off".into(),
            accent_source: "theme".into(),
            accent_colour: None,
            corner_radius: 8,
            soft_shadows: true,
            reduce_motion: false,
            cursor_blink: false,
            cursor_shape: TerminalCursor::Block,
            terminal_opacity: TERMINAL_OPACITY_MAX as u8,
            terminal_background: None,
            terminal_foreground: None,
            terminal_accent: None,
            dark_theme: "dark".into(),
            light_theme: "light".into(),
            themes: Default::default(),
        }
    }
}

impl AppearancePrefs {
    fn read(v: &Value) -> Self {
        let d = Self::default();
        let word = |key, choices: &[&str], default: String| {
            str_field(v, key).filter(|s| choices.contains(s)).map_or(default, str::to_owned)
        };
        let flag = |key, default| v.get(key).and_then(Value::as_bool).unwrap_or(default);
        let colour = |key| {
            str_field(v, key)
                .and_then(|s| s.strip_prefix('#'))
                .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|s| format!("#{}", s.to_ascii_lowercase()))
        };
        Self {
            backdrop: word("backdrop", &["off", "mica", "acrylic"], d.backdrop),
            accent_source: word("accentSource", &["theme", "system", "custom"], d.accent_source),
            accent_colour: colour("accentColour"),
            corner_radius: v.get("cornerRadius").and_then(Value::as_u64).map_or(d.corner_radius, |n| n.min(16) as u8),
            soft_shadows: flag("softShadows", d.soft_shadows),
            reduce_motion: flag("reduceMotion", d.reduce_motion),
            cursor_blink: flag("cursorBlink", d.cursor_blink),
            cursor_shape: str_field(v, "cursorShape").and_then(TerminalCursor::parse).unwrap_or_default(),
            terminal_opacity: v
                .get("terminalOpacity")
                .and_then(Value::as_i64)
                .map_or(d.terminal_opacity, terminal_opacity),
            terminal_background: colour("terminalBackground"),
            terminal_foreground: colour("terminalForeground"),
            terminal_accent: colour("terminalAccent"),
            dark_theme: theme_id(v, "darkTheme").unwrap_or(d.dark_theme),
            light_theme: theme_id(v, "lightTheme").unwrap_or(d.light_theme),
            themes: v["themes"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, value)| {
                    let t: theme::NamedTheme = serde_json::from_value(value.clone()).ok()?;
                    (id.starts_with("user-") && valid_theme_id(id) && t.validate().is_ok()).then(|| (id.clone(), t))
                })
                .collect(),
        }
    }

    fn json(&self) -> Value {
        json!({
            "backdrop": self.backdrop,
            "accentSource": self.accent_source,
            "accentColour": self.accent_colour,
            "cornerRadius": self.corner_radius,
            "softShadows": self.soft_shadows,
            "reduceMotion": self.reduce_motion,
            "cursorBlink": self.cursor_blink,
            "cursorShape": self.cursor_shape.key(),
            "terminalOpacity": self.terminal_opacity,
            "terminalBackground": self.terminal_background,
            "terminalForeground": self.terminal_foreground,
            "terminalAccent": self.terminal_accent,
            "darkTheme": self.dark_theme,
            "lightTheme": self.light_theme,
            "themes": self.themes,
        })
    }
}

/// A palette id: a short word of lower-case letters, digits and hyphens.
fn theme_id(v: &Value, key: &str) -> Option<String> {
    str_field(v, key).filter(|s| valid_theme_id(s)).map(str::to_owned)
}

fn valid_theme_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether a slug read from the file can name a folder.
fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
}

fn read_color(v: Option<&Value>, fallback: [u8; 3]) -> [u8; 3] {
    let Some(items) = v.and_then(Value::as_array).filter(|a| a.len() == 3) else { return fallback };
    let mut out = [0u8; 3];
    for (slot, item) in out.iter_mut().zip(items) {
        match item.as_u64().and_then(|n| u8::try_from(n).ok()) {
            Some(n) => *slot = n,
            None => return fallback,
        }
    }
    out
}

/// Reads [`Roots::config_file`]. A missing file, or a missing key, gives the defaults:
/// one account (`main`, named "Main", primary, the standard folders), `current` = `main`, workers
/// `Same`, embedded terminal on, archived and worker sessions hidden. The first account's folders always come from
/// `roots`, whatever the file says.
pub fn load(roots: &Roots) -> Config {
    load_checked(roots).0
}

fn read_settings(path: &std::path::Path) -> Result<Value, Refusal> {
    crate::util::check_parent(path, false)?;
    crate::util::regular_target(path)?;
    match crate::read_bounded(path, crate::APP_FILE_LIMIT) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|e| io_refusal("read settings", path, &e))?;
            if !value.is_object()
                || value.get("showUsage").is_some_and(|v| !v.is_boolean())
                || value.get("accounts").is_some_and(|v| !valid_accounts(v))
            {
                return Err(io_refusal("read settings", path, &"invalid settings object"));
            }
            Ok(value)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(io_refusal("read settings", path, &e)),
    }
}

fn valid_accounts(value: &Value) -> bool {
    let mut slugs = std::collections::HashSet::new();
    value.as_array().is_some_and(|entries| {
        entries.iter().all(|entry| {
            str_field(entry, "slug").is_some_and(|slug| valid_slug(slug) && slugs.insert(slug))
                && entry.get("name").is_none_or(|s| s.as_str().is_some_and(|s| !s.trim().is_empty()))
                && entry.get("color").is_none_or(|c| {
                    c.as_array().is_some_and(|a| a.len() == 3 && a.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255)))
                })
        })
    })
}

/// Settings › Remote as saved now, perhaps by another window. `None` when the file cannot be read.
pub fn saved_remote(roots: &Roots) -> Option<Remote> {
    read_settings(&roots.config_file()).ok().map(|file| Remote::read(&file["remote"]))
}

/// The second result is true when an existing config could not be trusted.
pub fn load_checked(roots: &Roots) -> (Config, bool) {
    let loaded = read_settings(&roots.config_file());
    let damaged = loaded.is_err();
    (parse(roots, loaded.unwrap_or(Value::Null), damaged), damaged)
}

/// The saved membership for a sync holding the config lock. Corruption is never a default opt-in.
pub(crate) fn saved_config(roots: &Roots) -> Result<Option<Config>, Refusal> {
    let raw = read_settings(&roots.config_file())
        .map_err(|_| Refusal::Invalid("The sharing accounts could not be read; nothing was synced.".into()))?;
    if let Some(share) = raw.get("settingsShare")
        && (!share.is_object()
            || share.get("master").is_some_and(|m| !m.is_string())
            || ["off", "separate"]
                .iter()
                .any(|k| share.get(*k).is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))))
    {
        return Err(Refusal::Invalid("The saved sharing choices could not be read; nothing was synced.".into()));
    }
    Ok((!raw.is_null()).then(|| parse(roots, raw, false)))
}

/// Whether Switch has run here before without writing `config.json` (an owner who never changed a
/// setting): any other file of its own beside where that file goes counts.
fn app_files_exist(roots: &Roots) -> bool {
    let path = roots.config_file();
    let Some(dir) = path.parent() else { return false };
    std::fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| e.path() != path))
}

fn parse(roots: &Roots, file: Value, damaged: bool) -> Config {
    let entries: &[Value] = file.get("accounts").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let main_entry = entries.iter().find(|e| str_field(e, "slug") == Some("main"));
    let mut accounts = vec![Account {
        slug: "main".into(),
        name: main_entry.and_then(|e| str_field(e, "name")).unwrap_or("Main").to_string(),
        color: read_color(main_entry.and_then(|e| e.get("color")), COLORS[0]),
        primary: true,
        cli_dir: roots.primary_cli_dir(),
        desktop_dir: roots.primary_desktop_dir(),
    }];
    for entry in entries {
        let Some(slug) = str_field(entry, "slug").filter(|s| valid_slug(s)) else { continue };
        if accounts.iter().any(|a| a.slug == slug) {
            continue;
        }
        let base = roots.accounts_dir().join(slug);
        let fallback = COLORS[accounts.len() % COLORS.len()];
        accounts.push(Account {
            slug: slug.to_string(),
            name: str_field(entry, "name").unwrap_or(slug).to_string(),
            color: read_color(entry.get("color"), fallback),
            primary: false,
            cli_dir: base.join("cli"),
            desktop_dir: base.join("desktop"),
        });
    }
    let known = |s: &str| accounts.iter().any(|a| a.slug == s);
    let current = str_field(&file, "current").filter(|s| known(s)).unwrap_or("main").to_string();
    let workers = match file.get("workers") {
        Some(Value::String(s)) if s == "other" => WorkersUse::Other,
        Some(Value::Object(o)) => match o.get("account").and_then(Value::as_str) {
            Some(s) if known(s) => WorkersUse::Account(s.to_string()),
            _ => WorkersUse::Same,
        },
        _ => WorkersUse::Same,
    };
    let flag = |k: &str, default: bool| file.get(k).and_then(Value::as_bool).unwrap_or(default);
    let embedded_terminal = flag("embeddedTerminal", true);
    let classic_terminal_view = flag("classicTerminalView", true);
    let keep_background_shells = flag("keepBackgroundShells", true);
    let show_archived = flag("showArchived", false);
    let show_workers = flag("showWorkers", false);
    let terminal_scheme = str_field(&file, "terminalScheme").filter(|s| !s.is_empty()).unwrap_or("auto").to_string();
    let terminal_font_size = file.get("terminalFontSize").map_or(TERMINAL_FONT_DEFAULT, |size| {
        if let Some(n) = size.as_i64() {
            n.clamp(i64::from(TERMINAL_FONT_MIN), i64::from(TERMINAL_FONT_MAX)) as u8
        } else if size.is_u64() {
            TERMINAL_FONT_MAX
        } else {
            TERMINAL_FONT_DEFAULT
        }
    });
    let window_theme =
        str_field(&file, "windowTheme").filter(|s| matches!(*s, "light" | "dark")).unwrap_or("system").to_string();
    let mut compact = crate::compact::Preferences::read(&file["compact"]);
    if damaged {
        compact.cleanup_handed_over = false;
    }
    let meaning = crate::meaning::Prefs::read(&file["meaning"]);
    let helpers = crate::helpers::Helpers::read(&file, &compact, &meaning);
    Config {
        accounts,
        current,
        workers,
        embedded_terminal,
        classic_terminal_view,
        keep_background_shells,
        idle_tabs: IdleTabs::read(&file["idleTabs"]),
        native_agent: NativeAgent::read(&file["nativeAgent"]).with_providers(&file["nativeProviders"]),
        native_instructions: NativeInstructions::read(&file["nativeInstructions"]),
        remote: Remote::read(&file["remote"]),
        show_archived,
        show_workers,
        show_usage: !damaged && flag("showUsage", true),
        notifications: Notifications::read(&file["notifications"]),
        show_hidden: flag("showHidden", false),
        sessions_mode: crate::grouping::Mode::ALL
            .into_iter()
            .find(|m| file["sessionsMode"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(m.label())))
            .unwrap_or(if flag("foldersView", false) { crate::grouping::Mode::Projects } else { Default::default() }),
        group_by_folder: flag("groupByFolder", flag("foldersView", false)),
        show_sittings: flag("showSittings", false),
        suggest_topics: flag("suggestTopics", false),
        settings_share: crate::settings_sync::Share::read(&file["settingsShare"]),
        terminal_scheme,
        terminal_default: str_field(&file, "terminalDefault").unwrap_or_default().to_owned(),
        terminal_font_size,
        window_theme,
        appearance: AppearancePrefs::read(&file["appearance"]),
        chat: ChatPrefs::read(&file["chat"]),
        compact,
        meaning,
        helpers,
        opencode_chat: flag("openCodeChat", true),
        show_opencode_sessions: flag("showOpenCodeSessions", true),
        updates: UpdatePrefs::read(&file["updates"]),
        welcome_seen: flag("welcomeSeen", damaged || !file.is_null() || app_files_exist(roots)),
        import_folder: str_field(&file, "importFolder").unwrap_or_default().to_owned(),
        build_folders: file["buildFolders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

/// Writes the settings (temporary file beside it, then rename), creating the folder.
pub fn save(roots: &Roots, config: &Config) -> Result<(), Refusal> {
    let path = roots.config_file();
    let _lock = lock_beside(&path)?;
    crate::util::regular_target(&path)?;
    let current = read_settings(&path)?;
    let mut config = config.clone();
    // Ordinary saves from another window must never restore a forgotten provider consent.
    config.compact = crate::compact::Preferences::read(&current["compact"]);
    config.show_usage = current["showUsage"].as_bool().unwrap_or(true);
    save_value(roots, &config)
}

/// Apply only this window's edits onto the file as it is now, field by field (inside groups such
/// as `appearance` too). Refuse only an edit another window made to the same field.
pub fn save_changes(roots: &Roots, baseline: &Config, edited: &Config) -> Result<Config, Refusal> {
    let path = roots.config_file();
    let _lock = lock_beside(&path)?;
    let mut disk = read_settings(&path)?;
    pin_migrated(&mut disk);
    let mut current = parse(roots, disk.clone(), false);
    // What an older Switch left out of the file is no change of its own.
    current.native_agent.keep_speed_tiers(&baseline.native_agent);
    let current = config_value(&current);
    let before = config_value(baseline);
    let after = config_value(edited);
    let mut merged = disk.as_object().cloned().unwrap_or_default();
    let mut conflicts = Vec::new();
    for (key, value) in after.as_object().expect("settings object") {
        if matches!(key.as_str(), "showUsage" | "compact") || before[key] == *value {
            continue;
        }
        let depth = merge_depth(key);
        let raw_group = depth == 2;
        let m = crate::merge::three_way(before.get(key), Some(value), current.get(key), depth);
        conflicts.extend(m.conflicts.into_iter().map(|p| [key.clone()].into_iter().chain(p).collect::<Vec<_>>()));
        if let Some(v) = m.value {
            if raw_group {
                // The typed view omits unrecognised palette versions and newer settings.
                // Apply only the validated delta to the raw object, keeping those bytes' values.
                let raw = merged.entry(key.clone()).or_insert(Value::Null);
                apply_visual_delta(raw, &current[key], &v);
            } else {
                merged.insert(key.clone(), v);
            }
        }
    }
    if let Some(first) = conflicts.first() {
        return Err(both_changed(first));
    }
    // Always written: a file without it counts as seen, so a setting saved before the welcome
    // opened would skip it (review L1). Once seen, in either, it stays seen.
    let seen = |v: &Value| v["welcomeSeen"].as_bool().unwrap_or(false);
    merged.insert("welcomeSeen".into(), Value::Bool(seen(&disk) || seen(&after)));
    let merged = Value::Object(merged);
    write_json(&path, &merged)?;
    Ok(parse(roots, merged, false))
}

fn both_changed(field: &[String]) -> Refusal {
    Refusal::Invalid(format!(
        "Another Claude Switch window changed the setting “{}” at the same time. That window's value is kept and this window now shows the current settings; change it again if you still want to.",
        field.join(" › ")
    ))
}

/// How deep two windows' changes to a setting are merged: groups whose raw object may hold keys
/// from a newer version go one level further.
fn merge_depth(key: &str) -> usize {
    if matches!(key, "appearance" | "chat") { 2 } else { 1 }
}

/// After a save: the settings as the file has them (`file`), with this window's edits made since
/// `sent` (what that save was handed) carried over, field by field as [`save_changes`] merges them.
/// `last` is what the file held of this window's settings: `sent` after a save that worked, the
/// baseline it was made against after one that failed, whose own change is not carried and shows
/// as not saved. An edit to a field another window changed since `last` is dropped and named in
/// the refusal. The carried edits are saved with the next save.
pub fn carry_edits(
    roots: &Roots,
    file: &Config,
    last: &Config,
    sent: &Config,
    now: &Config,
) -> (Config, Option<Refusal>) {
    let (last, sent, now) = (config_value(last), config_value(sent), config_value(now));
    let mut merged = config_value(file);
    let mut refused = None;
    for (key, value) in now.as_object().expect("settings object") {
        if sent[key] == *value {
            continue;
        }
        // These two are written at once and never by `save_changes`.
        if matches!(key.as_str(), "showUsage" | "compact") {
            merged[key] = value.clone();
            continue;
        }
        let depth = merge_depth(key);
        // `last` with only the later edits: a field changed both by a failed save and after it
        // has the later value.
        let edited = crate::merge::three_way(sent.get(key), last.get(key), Some(value), depth).value;
        let m = crate::merge::three_way(last.get(key), edited.as_ref(), merged.get(key), depth);
        if refused.is_none() {
            refused = m
                .conflicts
                .into_iter()
                .next()
                .map(|p| both_changed(&[key.clone()].into_iter().chain(p).collect::<Vec<_>>()));
        }
        merged[key] = m.value.unwrap_or(Value::Null);
    }
    (parse(roots, merged, false), refused)
}

/// What an older file only implied is written into it the first time it is written under the
/// lock, so that each migration runs once: the `helpers` record and the endpoints' cold waits.
fn pin_migrated(file: &mut Value) {
    pin_helpers(file);
    pin_cold_waits(file);
}

/// Writes the `helpers` record migrated from an older file into it the first time the file is
/// written, so the migration runs once: later changes (a consent forgotten, a model from another
/// provider, the file existing at all) never change the user's answers.
fn pin_helpers(file: &mut Value) {
    if file["helpers"].is_object() {
        return;
    }
    let compact = crate::compact::Preferences::read(&file["compact"]);
    let meaning = crate::meaning::Prefs::read(&file["meaning"]);
    let helpers = crate::helpers::Helpers::read(file, &compact, &meaning).json();
    if let Some(object) = file.as_object_mut() {
        object.insert("helpers".into(), helpers);
    } else {
        *file = json!({"helpers": helpers});
    }
}

/// Writes the endpoints' cold waits migrated from an older file into it the first time the file is
/// written: the single `coldMinutes` that stood for every endpoint (`nativeAgent.coldMinutes`) is
/// given to each endpoint without a saved wait of its own and removed, and nothing else changes.
/// Reading the file gives the same settings before and after; the file just stops carrying a key
/// no Switch writes.
fn pin_cold_waits(file: &mut Value) {
    let Some(agent) = file.get_mut("nativeAgent").and_then(Value::as_object_mut) else { return };
    if !agent.contains_key("coldMinutes") {
        return;
    }
    let old = native_agent::read_cold_minutes(&agent["coldMinutes"]);
    if let Some(old) = old
        && let Some(endpoints) = agent.get_mut("endpoints").and_then(Value::as_array_mut)
    {
        for e in endpoints.iter_mut().filter(|e| e.is_object()) {
            if native_agent::read_cold_minutes(&e["coldMinutes"]).is_none() {
                e["coldMinutes"] = json!(old);
            }
        }
    }
    agent.remove("coldMinutes");
}

fn apply_visual_delta(raw: &mut Value, old: &Value, new: &Value) {
    if old == new {
        return;
    }
    if let (Some(before), Some(after)) = (old.as_object(), new.as_object()) {
        if !raw.is_object() {
            *raw = json!({})
        }
        let fields = raw.as_object_mut().unwrap();
        for k in before.keys().filter(|k| !after.contains_key(*k)) {
            fields.remove(k);
        }
        for (k, v) in after {
            if before.get(k) != Some(v) {
                apply_visual_delta(fields.entry(k).or_insert(Value::Null), &old[k], v);
            }
        }
    } else {
        *raw = new.clone();
    }
}

pub fn set_usage(roots: &Roots, enabled: bool) -> Result<(), Refusal> {
    let path = roots.config_file();
    let _lock = lock_beside(&path)?;
    let mut current = read_settings(&path)?;
    pin_migrated(&mut current);
    current["showUsage"] = json!(enabled);
    write_json(&path, &current)
}

/// Updates handover preferences under the settings lock, without changing any other setting.
pub fn update_compact(
    roots: &Roots,
    update: impl FnOnce(&mut crate::compact::Preferences) -> Result<(), Refusal>,
) -> Result<crate::compact::Preferences, Refusal> {
    let path = roots.config_file();
    let _lock = lock_beside(&path)?;
    crate::util::regular_target(&path)?;
    let mut current = read_settings(&path)?;
    pin_migrated(&mut current);
    let mut compact = crate::compact::Preferences::read(&current["compact"]);
    update(&mut compact)?;
    current["compact"] = compact.json();
    write_json(&path, &current)?;
    Ok(compact)
}

/// Explicit recovery only. Keep the damaged bytes in a new, exclusively created sibling.
pub fn reset(roots: &Roots) -> Result<Config, Refusal> {
    let path = roots.config_file();
    let _lock = lock_beside(&path)?;
    crate::util::regular_target(&path)?;
    if read_settings(&path).is_ok() {
        return Err(Refusal::Invalid("Settings changed on disk. Restart to use the current settings.".into()));
    }
    let bytes = crate::read_bounded(&path, crate::APP_FILE_LIMIT)
        .map_err(|e| io_refusal("back up settings; move oversized files aside manually", &path, &e))?;
    let serial = crate::usage::now_ms();
    let backup = path.with_file_name(format!("config.broken.{}.{serial}.json", std::process::id()));
    crate::util::write_new_atomic(&backup, &bytes)?;
    let config = parse(roots, Value::Null, true); // Recover preferences without opting back into usage.
    if crate::read_bounded(&path, crate::APP_FILE_LIMIT).ok().as_deref() != Some(bytes.as_slice()) {
        return Err(Refusal::Invalid("Settings changed while being backed up.".into()));
    }
    save_value(roots, &config)?;
    Ok(config)
}

fn save_value(roots: &Roots, config: &Config) -> Result<(), Refusal> {
    write_json(&roots.config_file(), &config_value(config))
}

fn config_value(config: &Config) -> Value {
    let accounts: Vec<Value> =
        config.accounts.iter().map(|a| json!({"slug": a.slug, "name": a.name, "color": a.color})).collect();
    let workers = match &config.workers {
        WorkersUse::Same => json!("same"),
        WorkersUse::Other => json!("other"),
        WorkersUse::Account(s) => json!({"account": s}),
    };
    json!({
        "accounts": accounts,
        "current": config.current,
        "workers": workers,
        "embeddedTerminal": config.embedded_terminal,
        "classicTerminalView": config.classic_terminal_view,
        "keepBackgroundShells": config.keep_background_shells,
        "idleTabs": config.idle_tabs.json(),
        "nativeAgent": config.native_agent.json(),
        "nativeProviders": config.native_agent.providers_json(),
        "nativeInstructions": config.native_instructions.json(),
        "remote": config.remote.json(),
        "showArchived": config.show_archived,
        "showWorkers": config.show_workers,
        "showUsage": config.show_usage,
        "notifications": config.notifications.json(),
        "showHidden": config.show_hidden,
        "sessionsMode": config.sessions_mode.label().to_ascii_lowercase(),
        "groupByFolder": config.group_by_folder,
        "showSittings": config.show_sittings,
        "suggestTopics": config.suggest_topics,
        "settingsShare": config.settings_share.json(),
        "terminalScheme": config.terminal_scheme,
        "terminalDefault": config.terminal_default,
        "terminalFontSize": config.terminal_font_size,
        "windowTheme": config.window_theme,
        "appearance": config.appearance.json(),
        "chat": config.chat.json(),
        "compact": config.compact.json(),
        "meaning": config.meaning.json(),
        "helpers": config.helpers.json(),
        "showOpenCodeSessions": config.show_opencode_sessions,
        "openCodeChat": config.opencode_chat,
        "updates": config.updates.json(),
        "welcomeSeen": config.welcome_seen,
        "importFolder": config.import_folder,
        "buildFolders": config.build_folders,
    })
}

#[cfg(test)]
mod tests {
    use super::coordination::write_workers;
    use super::*;
    use crate::util::read_json;
    use crate::util::testing::{TempDir, config_with, put};

    #[test]
    fn a_failed_save_keeps_the_edits_made_while_it_ran_but_not_its_own() {
        let t = TempDir::new("carry-edits");
        let roots = t.roots();
        let file = load(&roots);
        // The save was handed `sent` (one change); while it ran, another setting changed.
        let mut sent = file.clone();
        sent.show_archived = !file.show_archived;
        let mut now = sent.clone();
        now.embedded_terminal = !file.embedded_terminal;
        let (kept, refused) = carry_edits(&roots, &file, &file, &sent, &now);
        assert!(refused.is_none());
        assert_eq!(kept.embedded_terminal, now.embedded_terminal, "the later edit is kept");
        assert_eq!(kept.show_archived, file.show_archived, "the failed change shows as not saved");
        // Nothing changed meanwhile: the file's settings.
        assert_eq!(carry_edits(&roots, &file, &file, &sent, &sent).0, file);
        // The same field changed again while the failing save ran: the later value is kept.
        sent.build_folders = vec!["C:/first".into()];
        now.build_folders = vec!["C:/second".into()];
        let (kept, refused) = carry_edits(&roots, &file, &file, &sent, &now);
        assert!(refused.is_none());
        assert_eq!(kept.build_folders, now.build_folders);
    }

    #[test]
    fn edits_carried_over_a_save_keep_what_another_window_changed() {
        let t = TempDir::new("carry-edits-other-window");
        let roots = t.roots();
        let mut sent = load(&roots);
        sent.native_agent.endpoints = vec![Endpoint { name: "Old".into(), ..Endpoint::default() }];
        // The other window removed the endpoint; the file has that after this window's save.
        let mut file = sent.clone();
        file.native_agent.endpoints.clear();
        // Another field of the same group, changed here meanwhile: both changes stay.
        let mut now = sent.clone();
        now.native_agent.mcp_imported = true;
        let (kept, refused) = carry_edits(&roots, &file, &sent, &sent, &now);
        assert!(refused.is_none());
        assert!(kept.native_agent.mcp_imported);
        assert!(kept.native_agent.endpoints.is_empty(), "the other window's change is not undone");
        // The same field changed in both: the other window's value stays, and it is said.
        now.native_agent.endpoints[0].base_url = "https://example.com".into();
        let (kept, refused) = carry_edits(&roots, &file, &sent, &sent, &now);
        assert!(refused.unwrap().to_string().contains("nativeAgent › endpoints"));
        assert!(kept.native_agent.mcp_imported);
        assert!(kept.native_agent.endpoints.is_empty());
    }

    /// An older Switch writes `nativeAgent` whole and does not know `speedTiers`: a file without
    /// them says nothing of them, and an empty list says that there are none.
    #[test]
    fn a_file_an_older_window_saved_without_speed_tiers_does_not_take_them_away() {
        let t = TempDir::new("speed-tiers-older");
        let roots = t.roots();
        let path = roots.config_file();
        let tiers = json!({"gpt-6.2-sol": [{"id": "priority", "note": "2x speed"}]});
        let endpoint = json!({"name": "ChatGPT", "baseUrl": "https://api.example", "format": "responses",
            "chatgpt": true, "models": [{"id": "gpt-6.2-sol"}], "speedTiers": tiers});
        put(&path, &json!({"nativeAgent": {"endpoints": [endpoint]}}).to_string());
        let here = load(&roots);
        assert_eq!(here.native_agent.endpoints[0].versions().len(), 1);

        let mut older = read_json(&path).unwrap();
        older["nativeAgent"]["endpoints"][0].as_object_mut().unwrap().remove("speedTiers");
        older["nativeAgent"]["mcpImported"] = json!(true);
        write_json(&path, &older).unwrap();
        // Not a change of the endpoints that this one would meet.
        let mut edited = here.clone();
        edited.native_agent.endpoints[0].cold_minutes = Some(12);
        let saved = save_changes(&roots, &here, &edited).unwrap();
        assert_eq!(saved.native_agent.endpoints[0].versions().len(), 1);
        assert!(saved.native_agent.mcp_imported, "the older window's own change is kept");
        let file = read_json(&path).unwrap();
        assert_eq!(file["nativeAgent"]["endpoints"][0]["speedTiers"], tiers, "and they are in the file again");

        let mut none = file.clone();
        none["nativeAgent"]["endpoints"][0]["speedTiers"] = json!({});
        write_json(&path, &none).unwrap();
        let mut edited = saved.clone();
        edited.show_hidden = !saved.show_hidden;
        assert!(save_changes(&roots, &saved, &edited).unwrap().native_agent.endpoints[0].versions().is_empty());
        assert_eq!(read_json(&path).unwrap()["nativeAgent"]["endpoints"][0]["speedTiers"], json!({}));
    }

    #[test]
    fn handover_agent_loads_valid_names_only_and_is_saved_without_republishing_other_preferences() {
        let t = TempDir::new("handover-agent");
        let roots = t.roots();
        let stale = load(&roots);
        assert_eq!(stale.compact.default_agent, None);
        update_compact(&roots, |p| {
            p.model = "fixture/model".into();
            p.consents.insert("fixture".into());
            p.set_default_agent(" plugin:nested:review_2 ")
        })
        .unwrap();
        let after = load(&roots);
        assert_eq!(after.compact.agent_for(None), Some("plugin:nested:review_2"));
        assert!(update_compact(&roots, |p| p.set_default_agent("plugin:--flag")).is_err());
        assert_eq!(load(&roots).compact, after.compact);
        let mut edited = stale.clone();
        edited.show_hidden = !stale.show_hidden;
        assert_eq!(save_changes(&roots, &stale, &edited).unwrap().compact, after.compact);
        update_compact(&roots, |p| p.set_default_agent(" ")).unwrap();
        let after = load(&roots);
        assert_eq!(after.compact.default_agent, None);
        assert_eq!(after.compact.model, "fixture/model");
        assert!(after.compact.consents.contains("fixture"));
        let path = roots.config_file();
        let mut on_disk = read_json(&path).unwrap();
        on_disk["compact"]["defaultAgent"] = json!("invalid agent");
        write_json(&path, &on_disk).unwrap();
        assert_eq!(load(&roots).compact, after.compact);
    }
    #[test]
    fn damaged_settings_disable_usage_and_reset_preserves_exact_bytes() {
        let t = TempDir::new("settings-recovery");
        let roots = t.roots();
        let path = roots.config_file();
        assert!(load_checked(&roots).0.show_usage);
        for damaged in ["not JSON", "null", r#"{"accounts":{}}"#, r#"{"showUsage":"false"}"#] {
            put(&path, damaged);
            let (cfg, broken) = load_checked(&roots);
            assert!(broken && !cfg.show_usage);
            assert!(save(&roots, &cfg).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        }
        let old = std::fs::read(&path).unwrap();
        let cfg = reset(&roots).unwrap();
        assert!(!cfg.show_usage && !load_checked(&roots).1);
        let backups = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.broken."))
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), old);
    }

    #[test]
    fn the_welcome_shows_on_a_first_start_only() {
        let t = TempDir::new("cfg-welcome");
        let roots = t.roots();
        let mut c = load(&roots);
        assert!(!c.welcome_seen, "no settings yet: a first start");
        save(&roots, &c).unwrap();
        assert!(!load(&roots).welcome_seen, "kept unseen until shown");
        c.welcome_seen = true;
        save(&roots, &c).unwrap();
        assert!(load(&roots).welcome_seen);
        put(&roots.config_file(), r#"{"current":"main"}"#);
        assert!(load(&roots).welcome_seen, "an install from before the welcome is not a first start");
        put(&roots.config_file(), "{not json");
        assert!(load(&roots).welcome_seen, "a damaged file is not a first start");
        // Switch ran before but never wrote config.json: its other files count.
        let t = TempDir::new("cfg-welcome-files");
        let roots = t.roots();
        put(&roots.config_file().with_file_name("settings-sync.json"), "{}");
        assert!(load(&roots).welcome_seen);
    }

    #[test]
    fn a_setting_saved_before_the_welcome_keeps_it_unseen() {
        let t = TempDir::new("cfg-welcome-changes");
        let roots = t.roots();
        let before = load(&roots);
        let mut edited = before.clone();
        edited.show_archived = !edited.show_archived;
        let saved = save_changes(&roots, &before, &edited).unwrap();
        assert!(!saved.welcome_seen && !load(&roots).welcome_seen, "the welcome still shows");
        let mut seen = saved.clone();
        seen.welcome_seen = true;
        save_changes(&roots, &saved, &seen).unwrap();
        assert!(load(&roots).welcome_seen);
        let mut other = load(&roots);
        other.show_archived = !other.show_archived;
        save_changes(&roots, &saved, &other).unwrap();
        assert!(load(&roots).welcome_seen, "never unseen again");
    }

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let t = TempDir::new("cfg-default");
        let roots = t.roots();
        let c = load(&roots);
        assert_eq!(c.accounts.len(), 1);
        let main = &c.accounts[0];
        assert_eq!((main.slug.as_str(), main.name.as_str(), main.primary), ("main", "Main", true));
        assert_eq!(main.cli_dir, roots.primary_cli_dir());
        assert_eq!(main.desktop_dir, roots.primary_desktop_dir());
        assert_eq!(c.current, "main");
        assert_eq!(c.workers, WorkersUse::Same);
        assert!(c.embedded_terminal && c.classic_terminal_view);
        assert!(c.keep_background_shells, "reaping is off by default");
        assert!(!c.show_archived);
        assert!(!c.show_workers);
        assert!(!c.show_hidden);
        assert_eq!(c.sessions_mode, crate::grouping::Mode::Recent);
        assert!(!c.group_by_folder && !c.show_sittings && !c.suggest_topics);
        assert_eq!((c.terminal_scheme.as_str(), c.terminal_font_size, c.window_theme.as_str()), ("auto", 13, "system"));
    }

    #[test]
    fn folders_view_migrates_without_affecting_an_explicit_new_mode() {
        use crate::grouping::Mode;
        let t = TempDir::new("cfg-list-modes");
        let roots = t.roots();
        let file = roots.config_file();
        put(&file, r#"{"foldersView":true}"#);
        let legacy = load(&roots);
        assert_eq!(legacy.sessions_mode, Mode::Projects);
        assert!(legacy.group_by_folder);
        save(&roots, &legacy).unwrap();
        assert_eq!(load(&roots), legacy);
        put(&file, r#"{"foldersView":true,"sessionsMode":"Topics","groupByFolder":false}"#);
        let modern = load(&roots);
        assert_eq!(modern.sessions_mode, Mode::Topics);
        assert!(!modern.group_by_folder);
    }

    #[test]
    fn settings_come_back_as_they_were_saved() {
        let t = TempDir::new("cfg-roundtrip");
        let roots = t.roots();
        let mut c = config_with(&roots, &[("work", "Work")]);
        c.accounts[0].name = "Home".into();
        c.current = "work".into();
        c.workers = WorkersUse::Account("work".into());
        c.embedded_terminal = false;
        c.classic_terminal_view = false;
        c.keep_background_shells = false;
        c.idle_tabs = IdleTabs { trim: false, sleep_minutes: 60 };
        c.show_archived = true;
        c.show_workers = true;
        c.show_hidden = true;
        c.sessions_mode = crate::grouping::Mode::Threads;
        c.group_by_folder = true;
        c.show_sittings = true;
        c.suggest_topics = true;
        c.terminal_scheme = "campbell".into();
        c.terminal_default = "wsl:Debian".into();
        c.terminal_font_size = 21;
        c.window_theme = "light".into();
        save(&roots, &c).unwrap();
        assert_eq!(load(&roots), c);
        let text = std::fs::read_to_string(roots.config_file()).unwrap();
        assert!(text.contains("\"showWorkers\": true") || text.contains("\"showWorkers\":true"), "{text}");
        c.workers = WorkersUse::Other;
        save(&roots, &c).unwrap();
        assert_eq!(load(&roots).workers, WorkersUse::Other);
    }

    #[test]
    fn the_native_agents_old_single_cold_wait_is_taken_over_by_its_endpoints() {
        let t = TempDir::new("cfg-native-cold");
        let roots = t.roots();
        let file = roots.config_file();
        put(
            &file,
            r#"{"nativeAgent":{"coldMinutes":55,"endpoints":[
                {"name":"Claude","baseUrl":"http://gw","format":"anthropic"},
                {"name":"GPT","baseUrl":"http://gw","format":"openai","coldMinutes":40}]}}"#,
        );
        let c = load(&roots);
        let own: Vec<_> = c.native_agent.endpoints.iter().map(|e| e.cold_minutes).collect();
        assert_eq!(own, [Some(55), Some(40)], "taken over; an endpoint's own wins");
        save(&roots, &c).unwrap();
        let raw = read_json(&file).unwrap();
        assert!(raw["nativeAgent"]["coldMinutes"].is_null(), "not written again");
        assert_eq!(raw["nativeAgent"]["endpoints"][0]["coldMinutes"], 55, "each endpoint's is");
        assert_eq!(load(&roots).native_agent, c.native_agent);
        // A window that saves another setting migrates the file as it finds it: the single value
        // is taken over in the file itself (see the test after this one).
        put(&file, r#"{"nativeAgent":{"coldMinutes":55,"endpoints":[{"name":"Claude","baseUrl":"http://gw"}]}}"#);
        let before = load(&roots);
        let mut edited = before.clone();
        edited.show_hidden = true;
        let saved = save_changes(&roots, &before, &edited).unwrap();
        assert_eq!(saved.native_agent.endpoints[0].cold_minutes, Some(55));
    }

    #[test]
    fn the_old_single_cold_wait_leaves_the_file_on_the_first_write_under_the_lock() {
        let t = TempDir::new("cfg-native-cold-write");
        let roots = t.roots();
        let file = roots.config_file();
        let old = r#"{"futureTop":1,"showHidden":true,"nativeAgent":{"coldMinutes":55,"future":true,
            "endpoints":[{"name":"Claude","baseUrl":"http://gw","format":"anthropic","future":1},
                         {"name":"GPT","baseUrl":"http://gw","coldMinutes":40}]}}"#;
        fn changes(roots: &Roots) {
            let before = load(roots);
            save_changes(roots, &before, &before).unwrap();
        }
        fn usage(roots: &Roots) {
            set_usage(roots, true).unwrap();
        }
        fn compact(roots: &Roots) {
            update_compact(roots, |_| Ok(())).unwrap();
        }
        let migrated = |write: fn(&Roots)| {
            put(&file, old);
            write(&roots);
            let raw = read_json(&file).unwrap();
            assert!(raw["nativeAgent"]["coldMinutes"].is_null(), "the single value is gone");
            let waits: Vec<_> =
                raw["nativeAgent"]["endpoints"].as_array().unwrap().iter().map(|e| e["coldMinutes"].clone()).collect();
            assert_eq!(waits, [json!(55), json!(40)], "taken over; an endpoint's own stays");
            assert_eq!(
                load(&roots).native_agent.endpoints.iter().map(|e| e.cold_minutes).collect::<Vec<_>>(),
                [Some(55), Some(40)]
            );
            // Everything else is as it was.
            assert_eq!(raw["futureTop"], 1);
            assert_eq!(raw["showHidden"], true);
            assert_eq!(raw["nativeAgent"]["future"], true);
            assert_eq!(raw["nativeAgent"]["endpoints"][0]["future"], 1);
            assert_eq!(raw["nativeAgent"]["endpoints"][0]["baseUrl"], "http://gw");
            // Nothing left to take over: a second write leaves the group as it is.
            write(&roots);
            assert_eq!(read_json(&file).unwrap(), raw, "it runs once");
        };
        for write in [changes as fn(&Roots), usage, compact] {
            migrated(write);
        }
        // Out of range: nothing to take over, and the key goes all the same.
        put(&file, r#"{"nativeAgent":{"coldMinutes":300,"endpoints":[{"name":"Claude","baseUrl":"http://gw"}]}}"#);
        usage(&roots);
        let raw = read_json(&file).unwrap();
        assert!(raw["nativeAgent"]["coldMinutes"].is_null());
        assert!(raw["nativeAgent"]["endpoints"][0].get("coldMinutes").is_none());
        assert_eq!(load(&roots).native_agent.endpoints[0].cold_minutes, None);
    }

    #[test]
    fn appearance_settings_accept_old_and_future_files_and_bound_font_size() {
        let t = TempDir::new("cfg-appearance");
        let roots = t.roots();
        let file = roots.config_file();
        for (json, size) in [
            (r#"{"futureKey":true}"#, 13),
            (r#"{"terminalFontSize":-1}"#, 9),
            (r#"{"terminalFontSize":100}"#, 24),
            (r#"{"terminalFontSize":18446744073709551615}"#, 24),
            (r#"{"terminalFontSize":"11","terminalScheme":42,"windowTheme":"sepia"}"#, 13),
        ] {
            put(&file, json);
            let c = load(&roots);
            assert_eq!(
                (c.terminal_scheme.as_str(), c.terminal_font_size, c.window_theme.as_str()),
                ("auto", size, "system")
            );
        }
        put(&file, r#"{"terminalScheme":"future-scheme","windowTheme":"dark"}"#);
        let c = load(&roots);
        save(&roots, &c).unwrap();
        assert_eq!(c.terminal_scheme, "future-scheme");
        assert_eq!(c.window_theme, "dark");
        assert_eq!(load(&roots), c);
    }

    #[test]
    fn visual_preferences_default_validate_and_round_trip() {
        let t = TempDir::new("cfg-visual");
        let roots = t.roots();
        let defaults = AppearancePrefs::default();
        assert_eq!(load(&roots).appearance, defaults);
        assert_eq!(
            (defaults.backdrop.as_str(), defaults.accent_source.as_str(), defaults.corner_radius),
            ("off", "theme", 8)
        );
        assert!(defaults.soft_shadows && !defaults.cursor_blink && !defaults.reduce_motion);
        assert_eq!((defaults.cursor_shape, defaults.terminal_opacity), (TerminalCursor::Block, 100));
        put(
            &roots.config_file(),
            r#"{"appearance":{"backdrop":"glass","accentSource":"cover","cornerRadius":"wide",
                "softShadows":null,"reduceMotion":"true","cursorBlink":99,"accentColour":"invalid",
                 "cursorShape":"beam","terminalOpacity":"80","terminalBackground":5,"unrecognised":true,
                 "darkTheme":"Black","lightTheme":"../x"}}"#,
        );
        assert_eq!(load(&roots).appearance, defaults);
        put(&roots.config_file(), r#"{"appearance":{"cornerRadius":999}}"#);
        assert_eq!(load(&roots).appearance.corner_radius, 16);
        let mut c = load(&roots);
        c.appearance = AppearancePrefs {
            backdrop: "acrylic".into(),
            accent_source: "custom".into(),
            accent_colour: Some(format!("#{:06x}", 32_408)),
            corner_radius: 0,
            soft_shadows: false,
            cursor_blink: true,
            cursor_shape: TerminalCursor::Underline,
            terminal_opacity: 80,
            reduce_motion: true,
            terminal_background: Some(format!("#{:06x}", 12_345)),
            terminal_foreground: Some(format!("#{:06x}", 54_321)),
            terminal_accent: Some(format!("#{:06x}", 22_222)),
            dark_theme: "warm-dark".into(),
            light_theme: "from-a-newer-version".into(),
            themes: Default::default(),
        };
        save(&roots, &c).unwrap();
        assert_eq!(load(&roots), c);
    }

    #[test]
    fn chat_settings_load_older_files_and_keep_newer_keys_through_a_merged_save() {
        let t = TempDir::new("cfg-chat");
        let roots = t.roots();
        put(&roots.config_file(), r#"{"showHidden":true,"terminalFontSize":15}"#);
        let old = load(&roots);
        assert_eq!(old.chat, ChatPrefs::default(), "a file from before the Chat page");
        assert!(old.show_hidden);
        put(
            &roots.config_file(),
            r#"{"futureTop":1,"chat":{"chips":["clear","future-chip"],"answerMenus":false,"futureKey":"kept"}}"#,
        );
        let start = load(&roots);
        assert_eq!(start.chat.chips, ["clear", "future-chip"]);
        let mut edited = start.clone();
        edited.chat.set_command(0, "/review --strict");
        edited.chat.answer_menus = true;
        let saved = save_changes(&roots, &start, &edited).unwrap();
        assert_eq!(saved.chat, edited.chat);
        let raw = read_json(&roots.config_file()).unwrap();
        assert_eq!(raw["chat"]["futureKey"], "kept");
        assert_eq!(raw["futureTop"], 1);
        assert_eq!(raw["chat"]["chips"], json!(["clear", "future-chip"]));
    }

    #[test]
    fn terminal_opacity_is_clamped_and_quantized_when_read() {
        for (raw, expected) in [(i64::MIN, 60), (62, 60), (63, 65), (97, 95), (i64::MAX, 100)] {
            assert_eq!(AppearancePrefs::read(&json!({ "terminalOpacity": raw })).terminal_opacity, expected);
        }
    }

    #[test]
    fn show_usage_defaults_on_and_can_be_disabled_persistently() {
        let t = TempDir::new("cfg-usage");
        let roots = t.roots();
        assert!(load(&roots).show_usage);
        set_usage(&roots, false).unwrap();
        let stale_off = load(&roots);
        assert!(!stale_off.show_usage);
        set_usage(&roots, true).unwrap();
        save(&roots, &stale_off).unwrap();
        assert!(load(&roots).show_usage);
    }

    #[test]
    fn two_windows_change_different_fields_of_one_group_and_only_the_same_field_is_refused() {
        let t = TempDir::new("cfg-two-windows");
        let roots = t.roots();
        let start = load(&roots);
        let mut one = start.clone();
        one.appearance.reduce_motion = !start.appearance.reduce_motion;
        let one_saved = save_changes(&roots, &start, &one).unwrap();
        let mut two = start.clone();
        two.appearance.soft_shadows = !start.appearance.soft_shadows;
        let saved = save_changes(&roots, &start, &two).expect("another field of appearance");
        assert_eq!(saved.appearance.reduce_motion, one.appearance.reduce_motion, "the other window's edit is kept");
        assert_eq!(saved.appearance.soft_shadows, two.appearance.soft_shadows);
        let mut font = one_saved.clone();
        font.terminal_font_size = 20;
        save_changes(&roots, &one_saved, &font).expect("one window, again");
        let mut other = saved.clone();
        other.terminal_font_size = 11;
        let e = save_changes(&roots, &saved, &other).expect_err("both set the font size").to_string();
        assert!(e.contains("terminalFontSize") && !e.contains("Restart"), "{e}");
        assert_eq!(load(&roots).terminal_font_size, 20);
    }

    #[test]
    fn account_add_and_remove_survive_an_unrelated_stale_font_save() {
        let t = TempDir::new("cfg-cross-window-accounts");
        let roots = t.roots();
        let main_only = load(&roots);
        let mut with_work = main_only.clone();
        let work = crate::accounts::add(&roots, &mut with_work, "Work").unwrap();
        let with_work = save_changes(&roots, &main_only, &with_work).unwrap();
        let mut font = main_only.clone();
        font.terminal_font_size = 18;
        let saved = save_changes(&roots, &main_only, &font).unwrap();
        assert!(saved.accounts.iter().any(|a| a.slug == work.slug));
        let mut removed = with_work.clone();
        crate::accounts::remove(&mut removed, &work.slug).unwrap();
        save_changes(&roots, &with_work, &removed).unwrap();
        font = saved.clone();
        font.terminal_font_size = 19;
        let saved = save_changes(&roots, &saved, &font).unwrap();
        assert_eq!(saved.accounts.len(), 1);
        assert_eq!(saved.terminal_font_size, 19);
        assert!(usage_permit(&roots, &work.cli_dir).is_none());
    }

    #[test]
    fn stale_settings_save_does_not_reverse_an_existing_usage_opt_out() {
        let t = TempDir::new("cfg-stale-usage");
        let roots = t.roots();
        let mut stale = load(&roots);
        put(&roots.config_file(), r#"{"showUsage":false}"#);
        stale.show_workers = true;
        save(&roots, &stale).unwrap();
        assert!(!load(&roots).show_usage);
        assert!(load(&roots).show_workers);
    }

    #[test]
    fn a_damaged_file_or_wrong_keys_give_the_defaults_for_those_keys() {
        let t = TempDir::new("cfg-damaged");
        let roots = t.roots();
        put(&roots.config_file(), "{oops");
        let c = load(&roots);
        assert_eq!((c.accounts.len(), c.current.as_str(), c.embedded_terminal), (1, "main", true));
        put(
            &roots.config_file(),
            r#"{"accounts":[{"slug":"work"},
                {"slug":"main","name":"Home"}],
               "current":"nobody","workers":{"account":"nobody"},"embeddedTerminal":"yes","showArchived":true}"#,
        );
        let c = load(&roots);
        assert_eq!(c.accounts.iter().map(|a| a.slug.as_str()).collect::<Vec<_>>(), ["main", "work"]);
        assert_eq!(c.accounts[0].name, "Home");
        assert_eq!(c.accounts[0].cli_dir, roots.primary_cli_dir());
        assert_eq!(c.accounts[1].name, "work");
        assert_eq!(c.accounts[1].color, COLORS[1]);
        assert_eq!(c.accounts[1].cli_dir, roots.accounts_dir().join("work").join("cli"));
        assert_eq!(c.current, "main");
        assert_eq!(c.workers, WorkersUse::Same);
        assert!(c.embedded_terminal);
        assert!(c.show_archived);
    }

    #[test]
    fn write_workers_keeps_foreign_keys() {
        let t = TempDir::new("cfg-workers");
        let roots = t.roots();
        let mut c = config_with(&roots, &[("work", "Work")]);
        c.workers = WorkersUse::Account("work".into());
        put(&roots.workers_file(), r#"{"workers":[{"name":"x","n":1.5}],"claudeWorkersUse":"old","z":null}"#);
        write_workers(&roots, &c).unwrap();
        let v = read_json(&roots.workers_file()).unwrap();
        assert_eq!(v["workers"], json!([{"name": "x", "n": 1.5}]));
        assert_eq!(v["z"], Value::Null);
        let dirs: Vec<String> = c.accounts.iter().map(|a| a.cli_dir.to_string_lossy().into_owned()).collect();
        assert_eq!(v["claudeAccounts"], json!(dirs));
        assert_eq!(v["claudeWorkersUse"], json!(dirs[1]));
        assert_eq!(v.as_object().unwrap().len(), 4);
    }

    #[test]
    fn write_workers_creates_a_missing_file_and_refuses_a_non_object() {
        let t = TempDir::new("cfg-workers-new");
        let roots = t.roots();
        let c = load(&roots);
        write_workers(&roots, &c).unwrap();
        let v = read_json(&roots.workers_file()).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 2);
        assert_eq!(v["claudeWorkersUse"], json!("same"));
        put(&roots.workers_file(), "[1,2]");
        assert!(matches!(write_workers(&roots, &c), Err(Refusal::Io(_))));
        assert_eq!(std::fs::read_to_string(roots.workers_file()).unwrap(), "[1,2]");
    }

    #[test]
    fn opencode_chat_setting_defaults_on_round_trips_and_ignores_invalid_values() {
        let t = TempDir::new("cfg-oc-chat");
        let roots = t.roots();
        let file = roots.config_file();
        let mut c = load(&roots);
        assert!(c.opencode_chat);
        put(&file, "{}");
        assert!(load(&roots).opencode_chat);
        assert!(c.show_opencode_sessions);
        c.show_opencode_sessions = false;
        c.opencode_chat = true;
        save(&roots, &c).unwrap();
        assert!(load(&roots).opencode_chat);
        assert!(!load(&roots).show_opencode_sessions);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"openCodeChat\""), "{text}");
        let mut edited = load(&roots);
        edited.opencode_chat = false;
        let saved = save_changes(&roots, &c, &edited).unwrap();
        assert!(!saved.opencode_chat && !load(&roots).opencode_chat);
        put(&file, r#"{"openCodeChat":"yes"}"#);
        let (fallback, damaged) = load_checked(&roots);
        assert!(!damaged && fallback.opencode_chat);
    }
}
