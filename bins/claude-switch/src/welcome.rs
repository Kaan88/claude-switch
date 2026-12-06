//! The welcome screen: shown by itself on the first start only (`Config::welcome_seen`), and from
//! About and the "⋯" menu later. Step 1 is what Switch needs (Claude Code's CLI, the accounts);
//! step 2 lists the optional extras, each found or not, with one line on what it adds and a way to
//! get it. "Skip" is always there. It reads only what is already detected elsewhere: the CLI on the
//! `PATH` (as `cc_update` looks), OpenCode (`compact_runner`), the claude-workers MCP server, the
//! handover plugin (`view::chat`), the desktop app (`launch::desktop_installed`).

use std::path::PathBuf;
use std::time::Instant;

use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::state::AppState;

/// "Back" on step 2.
const BACK: u32 = 901;
/// "Add account…" on step 1.
const ADD: u32 = 902;
/// "Copy the install line" when Claude Code's CLI is missing.
const COPY_INSTALL: u32 = 903;
/// A row's action on step 2: `EXTRA + index`.
const EXTRA: u32 = 910;

/// What is installed, read when the screen opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Claude Code's `claude.exe` on the `PATH`, or the native install's.
    pub claude: Option<PathBuf>,
    pub opencode: bool,
    pub workers: bool,
    pub plugin: bool,
    /// `None` while the desktop app is still being looked for.
    pub desktop: Option<bool>,
}

/// What a step-2 row's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open(&'static str),
}

/// One optional extra on step 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extra {
    pub name: &'static str,
    /// `None`: not known yet.
    pub found: Option<bool>,
    pub adds: &'static str,
    pub button: &'static str,
    pub action: Action,
}

/// The step-2 rows, in order.
pub fn extras(found: &Found) -> Vec<Extra> {
    vec![
        Extra {
            name: "OpenCode",
            found: Some(found.opencode),
            adds: "OpenCode tabs, and the models that write handover summaries.",
            button: "Install",
            action: Action::Open("https://opencode.ai"),
        },
        Extra {
            name: "claude-workers",
            found: Some(found.workers),
            adds: "An MCP server that lets Claude hand tasks to workers (Claude CLI, OpenCode, Codex).",
            button: "How to",
            action: Action::Open("https://github.com/Kaan88/claude-workers"),
        },
        Extra {
            name: "Handover plugin",
            found: Some(found.plugin),
            adds: "/switch-compact inside Claude Code, and the Handover chip in Chat.",
            button: "How to",
            action: Action::Open("https://github.com/Kaan88/claude-switch#switch-compact-inside-claude-code"),
        },
        Extra {
            name: "Claude desktop app",
            found: found.desktop,
            adds: "Opens sessions in the desktop app as any of your accounts.",
            button: "Install",
            action: Action::Open("https://claude.ai/download"),
        },
    ]
}

pub struct Welcome {
    step: u8,
    found: Found,
}

impl Welcome {
    pub fn new(found: Found) -> Self {
        Welcome { step: 1, found }
    }

    /// What is installed now.
    pub fn detect(st: &AppState) -> Found {
        let Some(roots) = st.source.roots() else {
            return Found {
                claude: Some(PathBuf::from("claude.exe")),
                opencode: true,
                workers: false,
                plugin: false,
                desktop: Some(true),
            };
        };
        let native = roots.home.join(".local").join("bin").join("claude.exe");
        let claude = crate::compact_runner::native_program("claude").or_else(|| native.is_file().then_some(native));
        let primary = roots.primary_cli_dir();
        let account = st.config.accounts.iter().find(|a| a.slug == st.config.current).map(|a| a.cli_dir.clone());
        Found {
            claude,
            opencode: crate::compact_runner::opencode().is_ok(),
            workers: primary.join("mcp-servers").join("workers").is_dir() || roots.workers_file().is_file(),
            plugin: crate::view::chat::handover_plugin_installed(
                Some(account.as_deref().unwrap_or(&primary)),
                Some(&primary),
                &roots.home,
            ),
            desktop: claude_switch_core::launch::desktop_installed(),
        }
    }

    pub fn draw(
        &self,
        (config, statuses): (
            &claude_switch_core::Config,
            &std::collections::HashMap<String, claude_switch_core::AccountStatus>,
        ),
        d: &mut Draw<'_>,
        p: &mut Painter,
        w: f32,
        h: f32,
    ) {
        let pal = d.pal;
        let card = dialog_card(600.0, 400.0 + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Welcome to Claude Switch");
        let x = card.x + DIALOG_PAD;
        let tw = card.w - 2.0 * DIALOG_PAD;
        let step = if self.step == 1 { "Step 1 of 2: what Switch needs" } else { "Step 2 of 2: optional extras" };
        p.text(Face::Ui, 13.0, x, card.y + 60.0, step, pal.muted, tw);
        let mut y = card.y + 92.0;
        let mut row = |p: &mut Painter,
                       d: &mut Draw<'_>,
                       ok: Option<bool>,
                       name: &str,
                       text: &str,
                       button: Option<(&str, u32)>| {
            let (mark, colour) = match ok {
                Some(true) => ("✓", pal.accent),
                Some(false) => ("–", pal.warn),
                None => ("…", pal.muted),
            };
            p.text(Face::Semibold, 14.0, x, y + 4.0, mark, colour, 16.0);
            let bw = button.map_or(0.0, |(label, _)| (p.measure(Face::Ui, 13.0, label) + 24.0).round());
            let lw = tw - 24.0 - if bw > 0.0 { bw + 12.0 } else { 0.0 };
            p.text(Face::Semibold, 13.0, x + 24.0, y + 4.0, name, pal.text, lw);
            p.paragraph_wrapped(Face::Ui, 12.0, x + 24.0, y + 12.0, lw, text, pal.muted, Wrap::Words);
            if let Some((label, id)) = button {
                d.button(p, Rect::new(x + tw - bw, y - 8.0, bw, 28.0), label, false, id);
            }
            y += 66.0;
        };
        if self.step == 1 {
            let claude = match &self.found.claude {
                Some(path) => format!("Found: {}", path.display()),
                None => format!(
                    "Not found. Switch opens your sessions in it. In PowerShell, run: {}",
                    crate::cc_update::INSTALL_LINE
                ),
            };
            let copy = self.found.claude.is_none().then_some(("Copy the install line", COPY_INSTALL));
            row(p, d, Some(self.found.claude.is_some()), "Claude Code CLI", &claude, copy);
            let names: Vec<String> = config
                .accounts
                .iter()
                .map(|a| {
                    let signed = statuses.get(&a.slug).is_some_and(|s| s.cli_logged_in);
                    format!("{} ({})", a.name, if signed { "signed in" } else { "not signed in" })
                })
                .collect();
            let accounts = format!(
                "{}. Each account is its own Claude login; add another to switch between them.",
                names.join(", ")
            );
            let any = statuses.values().any(|s| s.cli_logged_in);
            row(p, d, Some(any), "Accounts", &accounts, Some(("Add account…", ADD)));
            d.footer(p, footer, &[("Next", true, OK), ("Skip", false, CANCEL)]);
        } else {
            for (i, e) in extras(&self.found).iter().enumerate() {
                let state = match e.found {
                    Some(true) => "Found. ",
                    Some(false) => "Not found. ",
                    None => "Looking… ",
                };
                let button = (e.found != Some(true)).then_some((e.button, EXTRA + i as u32));
                row(p, d, e.found, e.name, &format!("{state}{}", e.adds), button);
            }
            d.footer(p, footer, &[("Done", true, OK), ("Back", false, BACK), ("Skip", false, CANCEL)]);
        }
    }

    /// A press on one of its controls. False when the screen closes.
    pub fn click(&mut self, st: &mut AppState, now: Instant, id: u32) -> bool {
        match id {
            OK if self.step == 1 => {
                self.step = 2;
                self.found = Welcome::detect(st);
                true
            }
            OK | CANCEL => false,
            BACK => {
                self.step = 1;
                true
            }
            ADD => {
                st.dialog = Some(crate::dialogs::name_dialog("Add an account", "", crate::dialogs::NameFor::Add));
                false
            }
            COPY_INSTALL => {
                st.cc_copy_install();
                true
            }
            _ if id >= EXTRA => {
                if let Some(Extra { action: Action::Open(url), .. }) = extras(&self.found).get((id - EXTRA) as usize) {
                    mdshared_ui::platform::open_url(url);
                    st.toast(format!("Opened {url}"), now);
                }
                true
            }
            _ => true,
        }
    }
}

/// Whether the welcome opens by itself now: on the first start, once nothing else is over the
/// window and Claude Code's update check does not hold the start.
pub fn due(seen: bool, demo: bool, busy: bool) -> bool {
    !seen && !demo && !busy
}

impl AppState {
    /// Opens the welcome screen and remembers that it was shown.
    pub fn open_welcome(&mut self) {
        let found = Welcome::detect(self);
        self.dialog = Some(Dialog::Welcome(Box::new(Welcome::new(found))));
        if !self.config.welcome_seen {
            self.config.welcome_seen = true;
            self.save_config();
        }
    }

    /// The welcome on the first start; true when it was opened.
    pub(crate) fn welcome_on_first_start(&mut self) -> bool {
        let busy = self.updates_hold_start() || !self.nothing_over() || self.restore.restoring();
        if !due(self.config.welcome_seen, self.source.is_demo(), busy) {
            return false;
        }
        self.open_welcome();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_once_on_a_first_start_and_never_over_something_else() {
        assert!(due(false, false, false));
        assert!(!due(true, false, false), "seen: never again by itself");
        assert!(!due(false, true, false), "not in the demo");
        assert!(!due(false, false, true), "not over a dialog or the update check");
    }

    #[test]
    fn opening_it_remembers_it_was_seen() {
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        st.config.welcome_seen = false;
        st.dialog = None;
        st.open_welcome();
        assert!(st.config.welcome_seen);
        assert!(matches!(st.dialog, Some(Dialog::Welcome(_))));
        // Skip closes it.
        crate::dialogs::click(&mut st, Instant::now(), CANCEL, 0.0);
        assert!(st.dialog.is_none());
    }

    #[test]
    fn the_extras_say_what_was_found_and_offer_a_way_to_get_the_rest() {
        let found = Found { claude: None, opencode: true, workers: false, plugin: false, desktop: None };
        let rows = extras(&found);
        let names: Vec<_> = rows.iter().map(|e| e.name).collect();
        assert_eq!(names, ["OpenCode", "claude-workers", "Handover plugin", "Claude desktop app"]);
        assert_eq!(rows.iter().map(|e| e.found).collect::<Vec<_>>(), [Some(true), Some(false), Some(false), None]);
        assert!(rows.iter().all(|e| matches!(e.action, Action::Open(u) if u.starts_with("https://"))));
        assert!(rows.iter().all(|e| !e.adds.is_empty()));
    }

    #[test]
    fn next_goes_to_the_extras_and_back_returns() {
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        st.open_welcome();
        crate::dialogs::click(&mut st, Instant::now(), OK, 0.0);
        assert!(matches!(&st.dialog, Some(Dialog::Welcome(w)) if w.step == 2));
        crate::dialogs::click(&mut st, Instant::now(), BACK, 0.0);
        assert!(matches!(&st.dialog, Some(Dialog::Welcome(w)) if w.step == 1));
        crate::dialogs::click(&mut st, Instant::now(), ADD, 0.0);
        assert!(matches!(&st.dialog, Some(Dialog::Name { .. })));
    }
}
