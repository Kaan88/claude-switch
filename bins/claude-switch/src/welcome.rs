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

/// Claude Code's program file name.
const CLAUDE_PROGRAM: &str = if cfg!(windows) { "claude.exe" } else { "claude" };

/// What is installed, read when the screen opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Claude Code's program on the `PATH`, or the native install's.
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
/// `None`: still looking, every row unknown.
pub fn extras(found: Option<&Found>) -> Vec<Extra> {
    let known = |f: fn(&Found) -> bool| found.map(f);
    let mut rows = vec![
        Extra {
            name: "OpenCode",
            found: known(|f| f.opencode),
            adds: "Optional: OpenCode tabs, and a model of your choice for handover summaries (Claude writes them otherwise). Asked once.",
            button: "Install",
            action: Action::Open("https://opencode.ai"),
        },
        Extra {
            name: "claude-workers",
            found: known(|f| f.workers),
            adds: if cfg!(windows) {
                "Optional: lets Claude hand tasks to workers (other Claude accounts, OpenCode, Codex). Windows: the installer from its Releases page; elsewhere setup.sh, then node workers.mjs add."
            } else {
                "Optional: lets Claude hand tasks to workers (other Claude accounts). Install: setup.sh, then node workers.mjs add."
            },
            button: "How to",
            action: Action::Open(if cfg!(windows) {
                "https://github.com/Kaan88/claude-workers/releases/latest"
            } else {
                claude_switch_core::helpers::WORKERS_REPO
            }),
        },
        Extra {
            name: "Handover plugin",
            found: known(|f| f.plugin),
            adds: "/switch-compact inside Claude Code, and the Handover chip in Chat.",
            button: "How to",
            action: Action::Open("https://github.com/Kaan88/claude-switch#switch-compact-inside-claude-code"),
        },
        Extra {
            name: "Claude desktop app",
            found: found.and_then(|f| f.desktop),
            adds: "Opens sessions in the desktop app as any of your accounts.",
            button: "Install",
            action: Action::Open("https://claude.ai/download"),
        },
    ];
    // OpenCode and the desktop app are off outside Windows (docs/LINUX-PORT.md): not offered.
    if !cfg!(windows) {
        rows.retain(|e| !matches!(e.name, "OpenCode" | "Claude desktop app"));
    }
    rows
}

/// What is installed, looked for on a worker thread (`PATH` walks, the plugin's discovery and the
/// desktop app's signature check).
fn detect(roots: &claude_switch_core::Roots, account: Option<PathBuf>, worker: bool) -> Found {
    let native = roots.home.join(".local").join("bin").join(CLAUDE_PROGRAM);
    let name = std::path::Path::new("claude");
    let private =
        if worker { crate::cc_update::own::program_for_worker(name) } else { crate::cc_update::own::program_for(name) };
    let claude = match private {
        Some(result) => result.ok(),
        None => crate::compact_runner::on_path("claude").or_else(|| native.is_file().then_some(native)),
    };
    let primary = roots.primary_cli_dir();
    Found {
        claude,
        // Off outside Windows: never offered, never asked about.
        opencode: cfg!(windows) && crate::compact_runner::opencode().is_ok(),
        // The bridge itself: a workers list left behind is not an installed claude-workers.
        workers: primary.join("mcp-servers").join("workers").join("workers.mjs").is_file(),
        plugin: crate::view::chat::handover_plugin_installed(
            Some(account.as_deref().unwrap_or(&primary)),
            Some(&primary),
            &roots.home,
        ),
        desktop: Some(claude_switch_core::launch::detect_desktop()),
    }
}

pub struct Welcome {
    step: u8,
    /// `None` until the look on a worker thread has ended.
    found: Option<Found>,
    job: Option<mdshared_app::job::Job<Found>>,
}

impl Welcome {
    /// Starts the look on a worker thread; the rows show "…" until it ends
    /// ([`AppState::take_welcome_job`]). The demo knows at once.
    pub fn start(st: &AppState) -> Self {
        let Some(roots) = st.source.roots().cloned() else {
            let found = Found {
                claude: Some(PathBuf::from(CLAUDE_PROGRAM)),
                opencode: cfg!(windows),
                workers: false,
                plugin: false,
                desktop: Some(true),
            };
            return Welcome { step: 1, found: Some(found), job: None };
        };
        let account = st.config.accounts.iter().find(|a| a.slug == st.config.current).map(|a| a.cli_dir.clone());
        let job = mdshared_app::job::Job::start(st.wake_fn(), move |_, _| detect(&roots, account, true)).ok();
        // A worker that could not start: look here once rather than never.
        let found = job.is_none().then(|| detect(st.source.roots().expect("real source"), None, false));
        Welcome { step: 1, found, job }
    }

    /// The card below the title: one height for both steps, so Skip and the primary button stay put.
    fn body_height(&self) -> f32 {
        400.0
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
        let card = dialog_card(600.0, self.body_height() + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Welcome to Claude Switch");
        let x = card.x + DIALOG_PAD;
        let tw = card.w - 2.0 * DIALOG_PAD;
        let step = if self.step == 1 { "Step 1 of 2: what Switch needs" } else { "Step 2 of 2: optional extras" };
        p.text(Face::Ui, 13.0, x, card.y + 60.0, step, pal.muted, tw);
        let mut y = card.y + 92.0;
        // Two rows on step 1 are spread over the card; four on step 2 fill it.
        let pitch = if self.step == 1 { 108.0 } else { 66.0 };
        let mut row = |p: &mut Painter,
                       d: &mut Draw<'_>,
                       ok: Option<bool>,
                       name: &str,
                       text: &str,
                       button: Option<(&str, u32)>,
                       wrap: Wrap| {
            let (mark, colour) = match ok {
                Some(true) => ("✓", pal.accent),
                Some(false) => ("–", pal.warn),
                None => ("…", pal.muted),
            };
            p.text(Face::Semibold, 14.0, x, y + 4.0, mark, colour, 16.0);
            let bw = button.map_or(0.0, |(label, _)| (p.measure(Face::Ui, 13.0, label) + 24.0).round());
            let lw = tw - 24.0 - if bw > 0.0 { bw + 12.0 } else { 0.0 };
            p.text(Face::Semibold, 13.0, x + 24.0, y + 4.0, name, pal.text, lw);
            let clip = p.clip(Rect::new(x + 24.0, y + 8.0, lw, 50.0));
            p.paragraph_wrapped(Face::Ui, 12.0, x + 24.0, y + 12.0, lw, text, pal.muted, wrap);
            p.restore(clip);
            if let Some((label, id)) = button {
                d.button(p, Rect::new(x + tw - bw, y - 8.0, bw, 28.0), label, false, id);
            }
            y += pitch;
        };
        if self.step == 1 {
            let claude_found = self.found.as_ref().map(|f| f.claude.is_some());
            let claude = match self.found.as_ref().map(|f| &f.claude) {
                None => "Looking…".to_owned(),
                Some(Some(path)) => format!("Found: {}", path.display()),
                Some(None) if config.updates.own_copy && crate::cc_update::own::platform().is_none() => {
                    crate::cc_update::own::UNSUPPORTED.into()
                }
                Some(None) if config.updates.own_copy => crate::cc_update::own::REINSTALL.into(),
                Some(None) => format!(
                    "Not found. Switch opens your sessions in it. {}, run: {}",
                    if cfg!(windows) { "In PowerShell" } else { "In a terminal" },
                    crate::cc_update::INSTALL_LINE
                ),
            };
            let copy = (claude_found == Some(false) && !config.updates.own_copy)
                .then_some(("Copy the install line", COPY_INSTALL));
            // A path has no spaces to break at.
            row(p, d, claude_found, "Claude Code CLI", &claude, copy, Wrap::Anywhere);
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
            row(p, d, Some(any), "Accounts", &accounts, Some(("Add account…", ADD)), Wrap::Words);
            p.text(
                Face::Ui,
                12.0,
                x,
                footer.y - 24.0,
                "Next shows optional extras. This screen is in About too.",
                pal.muted,
                tw,
            );
            d.footer_split(p, footer, &[("Next", true, OK), ("Skip", false, CANCEL)], &[], 0);
        } else {
            for (i, e) in extras(self.found.as_ref()).iter().enumerate() {
                let state = match e.found {
                    Some(true) => "Found. ",
                    Some(false) => "Not found. ",
                    None => "Looking… ",
                };
                let button = (e.found == Some(false)).then_some((e.button, EXTRA + i as u32));
                row(p, d, e.found, e.name, &format!("{state}{}", e.adds), button, Wrap::Words);
            }
            // Back sits on the left, so Skip and the primary button stay where they are on step 1.
            d.footer_split(p, footer, &[("Done", true, OK), ("Skip", false, CANCEL)], &[("Back", false, BACK)], 0);
        }
    }

    /// A press on one of its controls. False when the screen closes.
    pub fn click(&mut self, st: &mut AppState, now: Instant, id: u32) -> bool {
        match id {
            OK if self.step == 1 => {
                self.step = 2;
                true
            }
            OK | CANCEL => {
                // Found extras are asked about once as the screen closes; until a yes nothing changes.
                if !st.source.is_demo()
                    && let Some(found) = self.found.clone()
                    && let Some(question) = st.helper_question(found.opencode, found.workers, None)
                {
                    st.dialog = Some(question);
                }
                false
            }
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
                if let Some(Extra { action: Action::Open(url), .. }) =
                    extras(self.found.as_ref()).get((id - EXTRA) as usize)
                {
                    match crate::shell_open::open_url("Could not open the link", url) {
                        Ok(_) => st.toast(format!("Opened {url}"), now),
                        Err(e) => st.warn("Could not open the link", e.to_string()),
                    }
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
        self.dialog = Some(Dialog::Welcome(Box::new(Welcome::start(self))));
        if !self.config.welcome_seen {
            self.config.welcome_seen = true;
            self.save_config();
        }
    }

    /// The welcome's look has ended: its rows are filled in. True when something changed.
    pub(crate) fn take_welcome_job(&mut self) -> bool {
        let Some(Dialog::Welcome(w)) = &mut self.dialog else { return false };
        if !w.job.as_ref().is_some_and(|job| !job.running()) {
            return false;
        }
        let found = w.job.take().and_then(|job| job.take());
        // A worker that stopped leaves nothing to show as found.
        w.found = Some(found.unwrap_or_default());
        true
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
    fn a_real_install_with_an_old_config_opens_no_welcome_and_a_new_one_does() {
        let dir = crate::testing::Scratch::new("welcome-old");
        let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        let file = roots.config_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"current":"main"}"#).unwrap();
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        st.source = crate::source::Source::Real(roots.clone());
        st.config = st.source.load_config().0;
        st.dialog = None;
        assert!(!st.welcome_on_first_start());
        assert!(st.dialog.is_none());
        std::fs::remove_file(&file).unwrap();
        st.config = st.source.load_config().0;
        assert!(st.welcome_on_first_start(), "a first start");
        assert!(matches!(&st.dialog, Some(Dialog::Welcome(w)) if w.found.is_none() == w.job.is_some()));
    }

    #[test]
    fn the_extras_say_what_was_found_and_offer_a_way_to_get_the_rest() {
        let found = Found { claude: None, opencode: true, workers: false, plugin: false, desktop: None };
        let rows = extras(Some(&found));
        assert!(extras(None).iter().all(|e| e.found.is_none()), "still looking: nothing claimed");
        let names: Vec<_> = rows.iter().map(|e| e.name).collect();
        if cfg!(windows) {
            assert_eq!(names, ["OpenCode", "claude-workers", "Handover plugin", "Claude desktop app"]);
            assert_eq!(rows.iter().map(|e| e.found).collect::<Vec<_>>(), [Some(true), Some(false), Some(false), None]);
        } else {
            assert_eq!(names, ["claude-workers", "Handover plugin"], "OpenCode and the desktop app are off");
            assert_eq!(rows.iter().map(|e| e.found).collect::<Vec<_>>(), [Some(false), Some(false)]);
        }
        assert!(rows.iter().all(|e| matches!(e.action, Action::Open(u) if u.starts_with("https://"))));
        assert!(rows.iter().all(|e| !e.adds.is_empty()));
    }

    /// Skip and the primary button of the step, as drawn at 800 x 600.
    fn footer_hits(step: u8) -> (Rect, Rect, Rect) {
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::Gfx;
        let mut welcome = Welcome { step, found: Some(Found::default()), job: None };
        welcome.found = Some(Found { claude: Some("claude.exe".into()), ..Default::default() });
        let config = crate::demo::config();
        let mut gfx = Gfx::new();
        let mut bitmap = Bitmap::new(800, 600);
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let mut hits = Vec::new();
        let mut d = Draw::for_test(&mut hits, mdshared_ui::theme::DARK);
        welcome.draw((&config, &Default::default()), &mut d, &mut p, 800.0, 600.0);
        let find = |id: u32| hits.iter().find(|(_, t)| *t == crate::state::Target::Dialog(id)).map(|(r, _)| *r);
        (find(OK).unwrap(), find(CANCEL).unwrap(), find(BACK).unwrap_or_default())
    }

    #[test]
    fn skip_and_the_primary_button_stay_put_between_the_steps() {
        let (ok1, skip1, back1) = footer_hits(1);
        let (ok2, skip2, back2) = footer_hits(2);
        assert_eq!((ok1.x, ok1.y, ok1.w), (ok2.x, ok2.y, ok2.w));
        assert_eq!((skip1.x, skip1.y, skip1.w), (skip2.x, skip2.y, skip2.w));
        assert_eq!(back1.w, 0.0, "no Back on step 1");
        assert!(back2.w > 0.0 && back2.right() < skip2.x, "Back is on the left of step 2");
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
