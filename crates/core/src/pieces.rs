//! The outside pieces Switch leans on, each with found or not found and its version where it is
//! known, and what is hidden or off without it: Settings › Workers, "What Switch needs".
//!
//! Only plain data here; the app looks (`bins/claude-switch/src/pieces.rs`) and these functions
//! turn what it saw into rows, so they are tested over made-up detections.

use std::path::Path;

use serde_json::Value;

/// Whether a piece was found, with its version when one was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Found {
    /// Not looked for yet.
    #[default]
    Unknown,
    Missing,
    Present(Option<String>),
}

impl Found {
    pub fn of(present: bool, version: Option<String>) -> Self {
        if present { Self::Present(version) } else { Self::Missing }
    }

    pub fn present(&self) -> bool {
        matches!(self, Self::Present(_))
    }
}

/// The usage endpoint (undocumented, Claude Code's own): what the last reading of the shown
/// account came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Endpoint {
    #[default]
    NotAsked,
    /// Usage is switched off in Settings › Usage.
    Off,
    Answered,
    Failed(String),
}

/// What the app saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detected {
    pub cli: Found,
    pub desktop: Found,
    pub opencode: Found,
    pub workers: Found,
    pub node: Found,
    pub codex: Found,
    pub plugin: Found,
    /// The plugin is installed but switched off in the account's `enabledPlugins`.
    pub plugin_off: bool,
    pub usage: Endpoint,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub name: &'static str,
    /// "Found, 2.1.333", "Not found", "Looking…".
    pub state: String,
    pub ok: bool,
    /// What it gives when found; what is hidden or off, and why, when it is not.
    pub help: String,
}

fn state(found: &Found) -> String {
    match found {
        Found::Unknown => "Looking\u{2026}".into(),
        Found::Missing => "Not found".into(),
        Found::Present(Some(v)) => format!("Found, {v}"),
        Found::Present(None) => "Found".into(),
    }
}

fn piece(name: &'static str, found: &Found, gives: &str, without: &str) -> Piece {
    let help = if matches!(found, Found::Missing) { without } else { gives };
    Piece { name, state: state(found), ok: found.present(), help: help.into() }
}

/// The rows, in the order shown.
pub fn list(d: &Detected) -> Vec<Piece> {
    let mut rows = vec![
        piece(
            "Claude Code CLI",
            &d.cli,
            "Needed: every tab and Chat run it.",
            "Needed: install Claude Code; tabs cannot start without it.",
        ),
        piece(
            "Claude desktop app",
            &d.desktop,
            "Open a session in the desktop app.",
            "Optional: \u{201c}Desktop\u{201d} is greyed out.",
        ),
        piece(
            "OpenCode",
            &d.opencode,
            "OpenCode tabs and handover notes by a model of your choice.",
            "Optional: no OpenCode tabs; handover notes are written by Claude.",
        ),
        piece("claude-workers", &d.workers, "Workers and the Workers tab.", "Optional: no Workers tab and no workers."),
        piece("Node.js", &d.node, "Runs claude-workers.", "Needed by claude-workers only: workers cannot run."),
        piece(
            "Codex CLI",
            &d.codex,
            "GPT workers, and \u{201c}Open in Codex CLI\u{201d} after a handover.",
            "Optional: no GPT workers; the Codex button is hidden.",
        ),
    ];
    let mut plugin = piece(
        "Switch plugin",
        &d.plugin,
        "The Handover chip runs Claude Code's /switch-handover:switch-compact.",
        "Optional: the Handover chip opens Switch's own dialog instead.",
    );
    if d.plugin_off && d.plugin.present() {
        plugin.state.push_str(", switched off");
        plugin.ok = false;
        plugin.help = "Switched off in Claude Code: the Handover chip opens Switch's own dialog.".into();
    }
    rows.push(plugin);
    let (usage_state, ok, help) = match &d.usage {
        Endpoint::NotAsked => ("Not asked yet".to_owned(), false, "Usage bars show once it answers."),
        Endpoint::Off => ("Off".to_owned(), false, "Switched off in Settings › Usage: no usage bars."),
        Endpoint::Answered => ("Answers".to_owned(), true, "Usage bars beside the account."),
        Endpoint::Failed(why) => (
            format!("Failed: {why}"),
            false,
            "Undocumented and may change: the usage bars keep their last reading, if any.",
        ),
    };
    rows.push(Piece { name: "Usage endpoint", state: usage_state, ok, help: help.into() });
    rows
}

/// The version in a program's `--version` output: the first word that starts with a digit,
/// less a leading `v` ("v22.11.0", "codex-cli 0.46.0", "2.1.333 (Claude Code)").
pub fn version_line(output: &str) -> Option<String> {
    let line = output.lines().find(|l| !l.trim().is_empty())?;
    line.split_whitespace()
        .map(|w| w.strip_prefix('v').unwrap_or(w))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .map(|w| w.chars().take(40).collect())
}

/// `version` of a `package.json` (claude-workers').
pub fn package_version(package: &Value) -> Option<String> {
    package["version"].as_str().filter(|v| !v.is_empty()).map(|v| v.chars().take(40).collect())
}

/// The Switch plugin in Claude Code's `plugins/installed_plugins.json`, with the version of its
/// first entry.
pub fn plugin_found(installed: &Value) -> Found {
    let Some(plugins) = installed["plugins"].as_object() else { return Found::Missing };
    let entry = plugins.iter().find(|(key, _)| key.starts_with("switch-handover@"));
    match entry {
        None => Found::Missing,
        Some((_, list)) => {
            let first = list.as_array().and_then(|l| l.first()).unwrap_or(list);
            Found::Present(first["version"].as_str().map(|v| v.chars().take(40).collect()))
        }
    }
}

/// Whether the account's `settings.json` switches the plugin off.
pub fn plugin_switched_off(settings: &Value) -> bool {
    settings["enabledPlugins"].as_object().is_some_and(|plugins| {
        plugins.iter().any(|(key, on)| key.starts_with("switch-handover@") && on.as_bool() == Some(false))
    })
}

/// The desktop app's version from its executable's path: a Store package folder
/// (`Claude_1.2.3.0_x64__…`) or an `app-1.2.3` folder.
pub fn desktop_version(exe: &Path) -> Option<String> {
    exe.ancestors().filter_map(|p| p.file_name()?.to_str()).find_map(|name| {
        let v = if let Some(rest) = name.strip_prefix("Claude_") {
            rest.split('_').next()?
        } else {
            name.strip_prefix("app-")?
        };
        (v.starts_with(|c: char| c.is_ascii_digit()) && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .then(|| v.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row<'a>(rows: &'a [Piece], name: &str) -> &'a Piece {
        rows.iter().find(|p| p.name == name).unwrap()
    }

    #[test]
    fn every_piece_says_found_with_its_version_or_what_is_off_without_it() {
        let d = Detected {
            cli: Found::Present(Some("2.1.333".into())),
            desktop: Found::Missing,
            opencode: Found::Present(None),
            workers: Found::Missing,
            node: Found::Unknown,
            codex: Found::Present(Some("0.46.0".into())),
            plugin: Found::Missing,
            plugin_off: false,
            usage: Endpoint::Failed("not signed in".into()),
        };
        let rows = list(&d);
        assert_eq!(rows.len(), 8);
        let cli = row(&rows, "Claude Code CLI");
        assert_eq!((cli.state.as_str(), cli.ok), ("Found, 2.1.333", true));
        let desktop = row(&rows, "Claude desktop app");
        assert_eq!(desktop.state, "Not found");
        assert!(!desktop.ok && desktop.help.contains("greyed out"), "{}", desktop.help);
        assert_eq!(row(&rows, "OpenCode").state, "Found");
        assert!(row(&rows, "claude-workers").help.contains("no Workers tab"));
        assert_eq!(row(&rows, "Node.js").state, "Looking\u{2026}");
        assert!(row(&rows, "Codex CLI").help.starts_with("GPT workers"));
        assert!(row(&rows, "Switch plugin").help.contains("Switch's own dialog"));
        let usage = row(&rows, "Usage endpoint");
        assert_eq!(usage.state, "Failed: not signed in");
        assert!(!usage.ok && usage.help.contains("last reading"));
    }

    #[test]
    fn a_switched_off_plugin_and_the_usage_states_read_plainly() {
        let mut d = Detected { plugin: Found::Present(Some("0.1.10".into())), plugin_off: true, ..Default::default() };
        let plugin = row(&list(&d), "Switch plugin").clone();
        assert_eq!((plugin.state.as_str(), plugin.ok), ("Found, 0.1.10, switched off", false));
        d.plugin_off = false;
        assert!(row(&list(&d), "Switch plugin").ok);
        for (usage, shown, ok) in [
            (Endpoint::NotAsked, "Not asked yet", false),
            (Endpoint::Off, "Off", false),
            (Endpoint::Answered, "Answers", true),
        ] {
            d.usage = usage;
            let r = row(&list(&d), "Usage endpoint").clone();
            assert_eq!((r.state.as_str(), r.ok), (shown, ok));
        }
    }

    #[test]
    fn versions_are_read_from_output_package_files_plugin_lists_and_paths() {
        assert_eq!(version_line("v22.11.0\n").as_deref(), Some("22.11.0"));
        assert_eq!(version_line("codex-cli 0.46.0").as_deref(), Some("0.46.0"));
        assert_eq!(version_line("\n2.1.333 (Claude Code)").as_deref(), Some("2.1.333"));
        assert_eq!(version_line("no version here"), None);
        assert_eq!(package_version(&json!({"version": "3.6.0"})).as_deref(), Some("3.6.0"));
        assert_eq!(package_version(&json!({})), None);
        let installed = json!({"plugins": {"switch-handover@claude-switch": [{"version": "0.1.10"}], "other@x": []}});
        assert_eq!(plugin_found(&installed), Found::Present(Some("0.1.10".into())));
        assert_eq!(plugin_found(&json!({"plugins": {"other@x": []}})), Found::Missing);
        assert_eq!(plugin_found(&json!(null)), Found::Missing);
        assert!(plugin_switched_off(&json!({"enabledPlugins": {"switch-handover@claude-switch": false}})));
        assert!(!plugin_switched_off(&json!({"enabledPlugins": {"switch-handover@claude-switch": true}})));
        let store = Path::new("C:/Program Files/WindowsApps/Claude_6.28899.6.0_x64__pzs8sxrjxfjjc/app/Claude.exe");
        assert_eq!(desktop_version(store).as_deref(), Some("6.28899.6.0"));
        let squirrel = Path::new("C:/Users/u/AppData/Local/AnthropicClaude/app-1.10.0/claude.exe");
        assert_eq!(desktop_version(squirrel).as_deref(), Some("1.10.0"));
        assert_eq!(desktop_version(Path::new("C:/Programs/AnthropicClaude/claude.exe")), None);
    }
}
