//! The workers bridge's state folders, shared by the window: the default
//! (`%TEMP%\claude-workers`) and each folder an MCP server entry sets with `WORKERS_STATE_DIR`
//! (core's `bridge::folders`): OpenCode's config, each account's `.claude.json` and the `.mcp.json`
//! of the folders open in Claude tabs. The config files are looked at at most once a second, from
//! whichever reader asks ([`dirs`]), and read again only when one changed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use claude_switch_core::bridge::{self, folders::Folders, folders::Kind};
use claude_switch_core::{Account, Roots};

/// The least time between two looks at the config files.
const LOOK: Duration = Duration::from_secs(1);

struct Shared {
    folders: Folders,
    looked: Option<Instant>,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

/// The config files to look in for `roots`, `accounts` and the `projects` open in Claude tabs.
pub(crate) fn files(roots: &Roots, accounts: &[Account], projects: &[PathBuf]) -> Vec<(PathBuf, Kind)> {
    // OpenCode follows `$XDG_CONFIG_HOME` where it is set, on every system.
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let custom = std::env::var_os("OPENCODE_CONFIG").map(PathBuf::from);
    let mut files: Vec<(PathBuf, Kind)> =
        bridge::folders::opencode_files(&roots.home, xdg.as_deref(), custom.as_deref())
            .into_iter()
            .map(|f| (f, Kind::OpenCode))
            .collect();
    for account in accounts {
        files.push((claude_switch_core::accounts::claude_json(roots, account), Kind::Claude));
    }
    for project in projects {
        let file = project.join(".mcp.json");
        if !files.iter().any(|(f, _)| *f == file) {
            files.push((file, Kind::Claude));
        }
    }
    files
}

/// Sets the files looked in from now on (at start, and when accounts or open folders change).
pub(crate) fn set_files(home: &Path, files: Vec<(PathBuf, Kind)>) {
    let Ok(mut shared) = SHARED.lock() else { return };
    let shared = shared
        .get_or_insert_with(|| Shared { folders: Folders::new(bridge::folder(), home.to_path_buf()), looked: None });
    if shared.folders.files() != files.as_slice() {
        shared.folders.set_files(files);
        shared.looked = None;
    }
}

/// The folders, the default first. The config files are looked at again when the last look is
/// over a second old. Before [`set_files`] (the demo, tests): the default alone.
pub(crate) fn dirs() -> Vec<PathBuf> {
    let Ok(mut shared) = SHARED.lock() else { return vec![bridge::folder()] };
    let Some(shared) = shared.as_mut() else { return vec![bridge::folder()] };
    if shared.looked.is_none_or(|at| at.elapsed() >= LOOK) {
        shared.folders.refresh();
        shared.looked = Some(Instant::now());
    }
    shared.folders.dirs().to_vec()
}
