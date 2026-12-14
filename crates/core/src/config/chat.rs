//! Settings › Chat: the quick-command chips under the message box, what the Compact chip runs and
//! whether Chat answers the CLI's menus. Stored under `chat` in the settings file:
//!
//! ```json
//! "chat": {"chips": ["model", "effort", "context", "mode", "compact", "clear", "commands"],
//!          "commands": ["/review --strict", "", ""],
//!          "compactChip": "handover", "answerMenus": true, "goalNudges": 5, "engine": "json",
//!          "goalWaitMinutes": 30, "promptSuggestions": true}
//! ```
//!
//! Every key is optional; a missing or wrong one gives its default. A chip key this version does
//! not know (from a newer version) is kept in the list and not shown.

use serde_json::{Value, json};

/// The built-in chips, in their default order: key and the label Settings shows.
pub const QUICK_CHIPS: [(&str, &str); 7] = [
    ("model", "Model"),
    ("effort", "Effort"),
    ("context", "Context"),
    ("mode", "Permission mode"),
    ("compact", "Compact"),
    ("clear", "Clear"),
    ("commands", "Command list (/ …)"),
];

/// How many own commands Settings offers.
pub const OWN_COMMANDS: usize = 3;
const MAX_COMMAND: usize = 200;
const MAX_CHIPS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatPrefs {
    /// Chip keys, shown in this order; known ones from [`QUICK_CHIPS`], unknown ones kept.
    pub chips: Vec<String>,
    /// [`OWN_COMMANDS`] slots, each empty or a valid command line ("/name args").
    pub commands: Vec<String>,
    /// The Compact chip runs Switch's handover (`"handover"`, the default) or Claude Code's own
    /// `/compact` (`"cli"`).
    pub compact_handover: bool,
    /// Show the CLI's menus, pickers and permission prompts as cards Chat can answer.
    pub answer_menus: bool,
    /// How many reminders in a row a goal kept by Switch sends before it pauses (`goal`).
    pub goal_nudges: u8,
    /// Delay for a WAITING goal without a duration. Zero means Off.
    pub goal_wait_minutes: u8,
    /// How Chat talks to Claude Code, when the user chose (`engine`); `None` is the build's
    /// default, [`ChatEngine::Terminal`] until JSON mode is fully built (docs/JSON-MODE.md,
    /// "Settings"). Written only when chosen.
    pub engine: Option<ChatEngine>,
    /// Folders the user let a JSON-mode Claude Code start in, answering Switch's own question
    /// (`trustedFolders`; docs/JSON-MODE.md, "Trust"): `-p` skips Claude Code's trust question, so
    /// Switch asks for a folder Claude Code does not trust yet. Kept as [`folder_key`]s. Switch
    /// never writes Claude Code's own trust record.
    pub trusted_folders: Vec<String>,
    /// JSON mode: ask Claude Code for its guess at the next prompt after each turn
    /// (`promptSuggestions`; owner, Q7: a setting, off by default). Shown under the empty box,
    /// never sent by itself. Written only when on.
    pub prompt_suggestions: bool,
    /// Continue a session stopped on the usage limit once the limit resets
    /// (`continueAfterLimit`; DESIGN.md, "Continue after a usage limit"). Off by default until a
    /// real limit notice has been recorded. Written only when on.
    pub continue_after_limit: bool,
}

/// Resolves `folder` to its real, existing directory on disk (following symlinks/junctions and
/// collapsing `.` / `..`), stripping the Windows verbatim prefix. Returns `None` if `folder`
/// cannot be resolved or is not a directory.
pub fn resolve_trust_dir(folder: &std::path::Path) -> Option<std::path::PathBuf> {
    if folder.as_os_str().is_empty() {
        return None;
    }
    let real = std::fs::canonicalize(folder).ok()?;
    if !std::fs::metadata(&real).ok()?.is_dir() {
        return None;
    }
    #[cfg(windows)]
    {
        let s = real.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Some(std::path::PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Some(std::path::PathBuf::from(rest));
        }
    }
    Some(real)
}

/// How a folder is kept in [`ChatPrefs::trusted_folders`]: no trailing `/`; on Windows `/`
/// separators and lower case. On Linux and macOS as spelled: Linux and case-sensitive macOS
/// volumes distinguish `/src/Tool` from `/src/tool`, and canonicalization normalizes on-disk
/// casing on case-insensitive macOS volumes.
pub fn folder_key(folder: &std::path::Path) -> String {
    path_key(&folder.to_string_lossy())
}

/// [`folder_key`] for a path as text (the keys of Claude Code's `.claude.json`).
pub fn path_key(path: &str) -> String {
    let path = if cfg!(windows) {
        let p = path.replace('\\', "/");
        if let Some(rest) = p.strip_prefix("//?/UNC/") {
            format!("//{rest}")
        } else if let Some(rest) = p.strip_prefix("//?/") {
            rest.to_owned()
        } else {
            p
        }
    } else {
        path.to_owned()
    };
    let path = path.trim_end_matches('/');
    if cfg!(windows) { path.to_lowercase() } else { path.to_owned() }
}

/// At most this many trusted folders are kept (the oldest go first).
const MAX_TRUSTED: usize = 200;

/// How Chat talks to Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatEngine {
    /// Chat types into the terminal and reads its screen.
    Terminal,
    /// Chat speaks Claude Code's JSON mode over pipes (a stream tab).
    Json,
}

impl ChatEngine {
    /// The build's default while JSON mode is being built (owner: default only once fully built).
    pub const DEFAULT: ChatEngine = ChatEngine::Terminal;
}

impl Default for ChatPrefs {
    fn default() -> Self {
        Self {
            chips: QUICK_CHIPS.iter().map(|(key, _)| (*key).to_owned()).collect(),
            commands: vec![String::new(); OWN_COMMANDS],
            compact_handover: true,
            answer_menus: true,
            goal_nudges: crate::goal::DEFAULT_NUDGES,
            goal_wait_minutes: crate::goal::DEFAULT_WAIT_MINUTES,
            engine: None,
            trusted_folders: Vec::new(),
            prompt_suggestions: false,
            continue_after_limit: false,
        }
    }
}

impl ChatPrefs {
    pub(super) fn read(v: &Value) -> Self {
        let d = Self::default();
        let chips = v.get("chips").and_then(Value::as_array).map_or(d.chips, |items| {
            let mut chips: Vec<String> = Vec::new();
            for key in items.iter().filter_map(Value::as_str) {
                if valid_key(key) && !chips.iter().any(|c| c == key) && chips.len() < MAX_CHIPS {
                    chips.push(key.to_owned());
                }
            }
            chips
        });
        let mut commands: Vec<String> = v
            .get("commands")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(OWN_COMMANDS)
            .map(|c| c.as_str().and_then(command_line).unwrap_or_default())
            .collect();
        commands.resize(OWN_COMMANDS, String::new());
        let compact_handover = match v.get("compactChip").and_then(Value::as_str) {
            Some("cli") => false,
            Some("handover") => true,
            _ => d.compact_handover,
        };
        Self {
            chips,
            commands,
            compact_handover,
            answer_menus: v.get("answerMenus").and_then(Value::as_bool).unwrap_or(d.answer_menus),
            goal_nudges: v
                .get("goalNudges")
                .and_then(Value::as_u64)
                .filter(|n| (1..=u64::from(crate::goal::MAX_NUDGES)).contains(n))
                .map_or(d.goal_nudges, |n| n as u8),
            goal_wait_minutes: v
                .get("goalWaitMinutes")
                .and_then(Value::as_u64)
                .filter(|n| *n <= u64::from(crate::goal::MAX_WAIT_MINUTES))
                .map_or(d.goal_wait_minutes, |n| n as u8),
            engine: match v.get("engine").and_then(Value::as_str) {
                Some("json") => Some(ChatEngine::Json),
                Some("terminal") => Some(ChatEngine::Terminal),
                _ => None,
            },
            trusted_folders: v
                .get("trustedFolders")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|f| !f.is_empty() && f.len() <= 1024)
                .map(|f| folder_key(std::path::Path::new(f)))
                .take(MAX_TRUSTED)
                .collect(),
            prompt_suggestions: v.get("promptSuggestions").and_then(Value::as_bool).unwrap_or(d.prompt_suggestions),
            continue_after_limit: v
                .get("continueAfterLimit")
                .and_then(Value::as_bool)
                .unwrap_or(d.continue_after_limit),
        }
    }

    pub(super) fn json(&self) -> Value {
        let compact = if self.compact_handover { "handover" } else { "cli" };
        let mut v = json!({"chips": self.chips, "commands": self.commands, "compactChip": compact,
            "answerMenus": self.answer_menus, "goalNudges": self.goal_nudges, "goalWaitMinutes": self.goal_wait_minutes});
        if let Some(engine) = self.engine {
            v["engine"] = json!(match engine {
                ChatEngine::Json => "json",
                ChatEngine::Terminal => "terminal",
            });
        }
        if !self.trusted_folders.is_empty() {
            v["trustedFolders"] = json!(self.trusted_folders);
        }
        if self.prompt_suggestions {
            v["promptSuggestions"] = json!(true);
        }
        if self.continue_after_limit {
            v["continueAfterLimit"] = json!(true);
        }
        v
    }

    /// Whether the user let JSON mode start in `folder`'s resolved real directory or a resolved
    /// trusted root above it.
    pub fn trusts(&self, folder: &std::path::Path) -> bool {
        let Some(real) = resolve_trust_dir(folder) else { return false };
        let resolved_roots: Vec<String> = self
            .trusted_folders
            .iter()
            .filter_map(|root| resolve_trust_dir(std::path::Path::new(root)))
            .map(|p| folder_key(&p))
            .collect();
        real.ancestors().any(|p| resolved_roots.contains(&folder_key(p)))
    }

    /// Notes the user's answer for `folder`'s resolved real directory. Whether it was new.
    pub fn trust(&mut self, folder: &std::path::Path) -> bool {
        let Some(real) = resolve_trust_dir(folder) else { return false };
        let key = folder_key(&real);
        if key.is_empty() || self.trusted_folders.contains(&key) {
            return false;
        }
        self.trusted_folders.push(key);
        if self.trusted_folders.len() > MAX_TRUSTED {
            self.trusted_folders.remove(0);
        }
        true
    }

    /// The engine new Claude tabs start in: the user's choice, else the build's default.
    pub fn engine(&self) -> ChatEngine {
        self.engine.unwrap_or(ChatEngine::DEFAULT)
    }

    /// The known chips that are shown, in order.
    pub fn shown(&self) -> impl Iterator<Item = &str> {
        self.chips.iter().map(String::as_str).filter(|key| QUICK_CHIPS.iter().any(|(k, _)| k == key))
    }

    /// The own commands that are set, with their slot.
    pub fn own(&self) -> impl Iterator<Item = (usize, &str)> {
        self.commands.iter().enumerate().filter(|(_, c)| !c.is_empty()).map(|(i, c)| (i, c.as_str()))
    }

    /// Puts `key` at `slot` of the known chips (swapping with the chip there, or appending), or
    /// hides it with `None` at that slot. Unknown keys keep their place after the known ones.
    pub fn set_slot(&mut self, slot: usize, key: Option<&str>) {
        let mut known: Vec<String> = self.shown().map(str::to_owned).collect();
        let unknown: Vec<String> =
            self.chips.iter().filter(|c| !QUICK_CHIPS.iter().any(|(k, _)| k == c)).cloned().collect();
        match key.filter(|key| QUICK_CHIPS.iter().any(|(k, _)| k == key)) {
            None => {
                if slot < known.len() {
                    known.remove(slot);
                }
            }
            Some(key) => {
                let from = known.iter().position(|c| c == key);
                match (from, slot < known.len()) {
                    (Some(from), true) => known.swap(from, slot),
                    (Some(_), false) => {}
                    (None, true) => known[slot] = key.to_owned(),
                    (None, false) => known.push(key.to_owned()),
                }
            }
        }
        known.extend(unknown);
        self.chips = known;
    }

    /// Sets own command `slot` from typed text; false (nothing changed) when it is not a command
    /// line. Empty text clears the slot; the leading "/" may be left out.
    pub fn set_command(&mut self, slot: usize, text: &str) -> bool {
        let Some(line) = command_line(text) else { return false };
        let Some(entry) = self.commands.get_mut(slot) else { return false };
        *entry = line;
        true
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

/// A typed command as stored: trimmed, with a leading "/", the name as the CLI's command names
/// (`plugin:name`, letters, digits, `-`, `_`, `.`), the rest one line of printable text. Empty
/// text is the empty command.
pub fn command_line(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    let body = text.strip_prefix('/').unwrap_or(text);
    let (name, args) = body.split_once(' ').map_or((body, ""), |(n, a)| (n, a.trim()));
    let name_ok = !name.is_empty()
        && name.len() <= 96
        && name.split(':').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        });
    let line = if args.is_empty() { format!("/{name}") } else { format!("/{name} {args}") };
    (name_ok && !args.chars().any(char::is_control) && line.len() <= MAX_COMMAND).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_wrong_keys_give_defaults_and_unknown_chips_are_kept() {
        assert_eq!(ChatPrefs::read(&Value::Null), ChatPrefs::default());
        assert_eq!(ChatPrefs::read(&json!({"chips": 3, "commands": "x", "answerMenus": "no"})), ChatPrefs::default());
        let p = ChatPrefs::read(&json!({
            "chips": ["clear", "future-chip", "model", "clear", "Bad Key", 7],
            "commands": ["/review  --strict ", "not a\u{7}command", "skill:go", "/fourth"],
            "answerMenus": false,
        }));
        assert_eq!(p.chips, ["clear", "future-chip", "model"]);
        assert_eq!(p.shown().collect::<Vec<_>>(), ["clear", "model"]);
        assert_eq!(p.commands, ["/review --strict", "", "/skill:go"]);
        assert!(!p.answer_menus);
        assert!(p.compact_handover, "the Compact chip runs Switch's handover by default");
        assert_eq!(ChatPrefs::read(&p.json()), p);
    }

    #[test]
    fn the_compact_chip_choice_is_saved_and_a_wrong_value_gives_the_handover() {
        assert!(ChatPrefs::default().compact_handover);
        let cli = ChatPrefs::read(&json!({"compactChip": "cli"}));
        assert!(!cli.compact_handover);
        assert_eq!(cli.json()["compactChip"], "cli");
        assert_eq!(ChatPrefs::read(&cli.json()), cli);
        assert_eq!(ChatPrefs::default().json()["compactChip"], "handover");
        for wrong in [json!("CLI"), json!(false), json!(null)] {
            assert!(ChatPrefs::read(&json!({"compactChip": wrong})).compact_handover);
        }
    }

    #[test]
    fn the_goal_reminder_limit_is_five_unless_a_valid_one_is_saved() {
        assert_eq!(ChatPrefs::default().goal_nudges, 5);
        let p = ChatPrefs::read(&json!({"goalNudges": 12}));
        assert_eq!(p.goal_nudges, 12);
        assert_eq!(ChatPrefs::read(&p.json()), p);
        for wrong in [json!(0), json!(51), json!(-3), json!("8"), json!(2.5), json!(null)] {
            assert_eq!(ChatPrefs::read(&json!({"goalNudges": wrong})).goal_nudges, 5);
        }
    }

    #[test]
    fn old_chat_settings_enable_waiting_nudges_and_off_round_trips() {
        assert_eq!(ChatPrefs::read(&json!({"goalNudges": 3})).goal_wait_minutes, 30);
        for minutes in [0, 1, 17, 240] {
            let prefs = ChatPrefs::read(&json!({"goalWaitMinutes": minutes}));
            assert_eq!(prefs.goal_wait_minutes, minutes);
            assert_eq!(ChatPrefs::read(&prefs.json()), prefs);
        }
        for bad in [json!(-1), json!(241), json!(3.5), json!("30"), json!(false)] {
            assert_eq!(ChatPrefs::read(&json!({"goalWaitMinutes": bad})).goal_wait_minutes, 30);
        }
    }

    #[test]
    fn prompt_suggestions_are_off_unless_turned_on_and_written_only_when_on() {
        assert!(!ChatPrefs::default().prompt_suggestions);
        assert!(ChatPrefs::default().json().get("promptSuggestions").is_none());
        assert!(!ChatPrefs::read(&json!({"promptSuggestions": "yes"})).prompt_suggestions);
        let on = ChatPrefs::read(&json!({"promptSuggestions": true}));
        assert!(on.prompt_suggestions);
        assert_eq!(on.json()["promptSuggestions"], true);
        assert_eq!(ChatPrefs::read(&on.json()), on);
    }

    #[test]
    fn continue_after_the_limit_is_off_unless_turned_on_and_written_only_when_on() {
        assert!(!ChatPrefs::default().continue_after_limit);
        assert!(ChatPrefs::default().json().get("continueAfterLimit").is_none());
        let on = ChatPrefs::read(&json!({"continueAfterLimit": true}));
        assert!(on.continue_after_limit);
        assert_eq!(ChatPrefs::read(&on.json()), on);
    }

    #[test]
    fn trusted_folders_are_kept_by_key_and_cover_the_folders_below() {
        let t = crate::util::testing::TempDir::new("trust-keys");
        let repo = t.0.join("Work").join("Repo");
        let sub = repo.join("sub");
        let outside = t.0.join("Work").join("Outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut p = ChatPrefs::default();
        assert!(p.json().get("trustedFolders").is_none(), "none: not written");
        assert!(p.trust(&repo));
        assert!(!p.trust(&repo), "the same folder");
        assert!(p.trusts(&sub));
        assert!(!p.trusts(&t.0.join("Work")));
        // Lexical traversal out of a trusted folder must not inherit trust.
        assert!(!p.trusts(&repo.join("..").join("Outside")));
        // Non-existent folders are never trusted.
        assert!(!p.trusts(&repo.join("does-not-exist")));
        assert_eq!(ChatPrefs::read(&p.json()), p);
        assert!(ChatPrefs::read(&json!({"trustedFolders": [3, ""]})).trusted_folders.is_empty());
    }

    #[test]
    fn link_inside_trusted_folder_pointing_outside_does_not_inherit_trust() {
        let t = crate::util::testing::TempDir::new("trust-link");
        let trusted = t.0.join("trusted");
        let outside = t.0.join("outside");
        std::fs::create_dir_all(&trusted).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let escape = trusted.join("escape");
        #[cfg(windows)]
        crate::share::junction::create(&escape, &outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &escape).unwrap();

        let mut p = ChatPrefs::default();
        assert!(p.trust(&trusted));
        assert!(p.trusts(&trusted));
        assert!(!p.trusts(&escape), "link to outside must not inherit parent trust");
        assert!(!p.trusts(&outside));
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&escape);
    }

    #[test]
    fn path_key_preserves_case_on_non_windows_for_case_sensitive_volumes() {
        if !cfg!(windows) {
            assert_ne!(path_key("/Volumes/CS/Project"), path_key("/Volumes/CS/project"));
        }
    }

    #[test]
    fn the_engine_is_written_only_when_chosen_and_defaults_to_the_terminal() {
        let d = ChatPrefs::default();
        assert_eq!(d.engine(), ChatEngine::Terminal, "JSON mode is off until it is fully built");
        assert!(d.json().get("engine").is_none(), "not chosen: not written, so the default can move");
        let json = ChatPrefs::read(&json!({"engine": "json"}));
        assert_eq!(json.engine(), ChatEngine::Json);
        assert_eq!(json.json()["engine"], "json");
        assert_eq!(ChatPrefs::read(&json.json()), json);
        let terminal = ChatPrefs::read(&json!({"engine": "terminal"}));
        assert_eq!(terminal.engine, Some(ChatEngine::Terminal));
        for wrong in [json!("JSON"), json!(true), json!(null)] {
            assert_eq!(ChatPrefs::read(&json!({"engine": wrong})).engine, None);
        }
    }

    #[test]
    fn slots_swap_hide_and_append_without_losing_unknown_chips() {
        let mut p = ChatPrefs { chips: vec!["model".into(), "x-new".into(), "clear".into()], ..Default::default() };
        p.set_slot(0, Some("clear"));
        assert_eq!(p.chips, ["clear", "model", "x-new"]);
        p.set_slot(1, None);
        assert_eq!(p.chips, ["clear", "x-new"]);
        p.set_slot(5, Some("effort"));
        assert_eq!(p.chips, ["clear", "effort", "x-new"]);
        p.set_slot(0, Some("context"));
        assert_eq!(p.chips, ["context", "effort", "x-new"]);
        p.set_slot(0, Some("unknown"));
        assert_eq!(p.chips, ["effort", "x-new"], "an unknown key at a slot hides it");
    }

    #[test]
    fn own_commands_are_validated_and_slots_keep_their_place() {
        let mut p = ChatPrefs::default();
        assert!(p.set_command(1, "review src/main.rs"));
        assert_eq!(p.commands, ["", "/review src/main.rs", ""]);
        assert!(!p.set_command(1, "/"));
        assert!(!p.set_command(1, "/-flag"));
        assert!(!p.set_command(9, "/x"));
        assert_eq!(p.own().collect::<Vec<_>>(), [(1, "/review src/main.rs")]);
        assert!(p.set_command(1, "  "));
        assert_eq!(p.own().count(), 0);
    }
}
