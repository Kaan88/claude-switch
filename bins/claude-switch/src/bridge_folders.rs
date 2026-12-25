//! The workers bridge's state folders, shared by the window: the default
//! (`%TEMP%\claude-workers`) and each local folder an MCP server entry sets with
//! `WORKERS_STATE_DIR` (core's `bridge::folders`): OpenCode's config, each account's `.claude.json`
//! and the `.mcp.json` of the folders open in Claude tabs, there only for the servers that tab's
//! account approved for the folder. The config files are looked at at most once a second, from
//! whichever reader asks ([`dirs`]), read again only when one changed, and read and parsed outside
//! the shared lock: the window thread only ever takes it for a moment ([`set_files`]).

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
    /// A look is under way (outside the lock).
    looking: bool,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

/// The config files to look in for `roots` and `accounts`, and the folders open in Claude tabs
/// with the account each tab runs as (`projects`).
pub(crate) fn files(roots: &Roots, accounts: &[Account], projects: &[(PathBuf, Account)]) -> Vec<(PathBuf, Kind)> {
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
    // The native agent's own MCP list (roadmap M4 A5).
    files.push((roots.config_file(), Kind::Native));
    for (project, account) in projects {
        let file = project.join(".mcp.json");
        let approvals = claude_switch_core::accounts::claude_json(roots, account);
        let kind = Kind::Project { approvals };
        if !files.iter().any(|(f, k)| *f == file && *k == kind) {
            files.push((file, kind));
        }
    }
    files
}

/// Sets the files looked in from now on (at start, and when accounts or open folders change).
pub(crate) fn set_files(home: &Path, files: Vec<(PathBuf, Kind)>) {
    let Ok(mut shared) = SHARED.lock() else { return };
    let shared = shared.get_or_insert_with(|| Shared {
        folders: Folders::new(bridge::folder(), home.to_path_buf()),
        looked: None,
        looking: false,
    });
    if shared.folders.files() != files.as_slice() {
        shared.folders.set_files(files);
        shared.looked = None;
    }
}

/// Looks at the config files again when the last look is over a second old, reading them outside
/// the lock, and gives the folders as `pick` takes them. Before [`set_files`] (the demo, tests):
/// the default alone.
fn with_folders(pick: impl Fn(&Folders) -> Vec<PathBuf>) -> Vec<PathBuf> {
    let mut folders = {
        let Ok(mut guard) = SHARED.lock() else { return vec![bridge::folder()] };
        let Some(shared) = guard.as_mut() else { return vec![bridge::folder()] };
        if shared.looking || shared.looked.is_some_and(|at| at.elapsed() < LOOK) {
            return pick(&shared.folders);
        }
        shared.looking = true;
        shared.folders.clone()
    };
    folders.refresh();
    let Ok(mut guard) = SHARED.lock() else { return pick(&folders) };
    let Some(shared) = guard.as_mut() else { return pick(&folders) };
    shared.looking = false;
    shared.looked = Some(Instant::now());
    // The files changed meanwhile: what was read is for the old list, so it is not kept.
    if shared.folders.files() == folders.files() {
        shared.folders = folders;
    } else {
        shared.looked = None;
    }
    pick(&shared.folders)
}

/// The folders, the default first.
pub(crate) fn dirs() -> Vec<PathBuf> {
    with_folders(|f| f.dirs().to_vec())
}

/// The folders as the config files set them now, for one read off the window's thread: at start
/// [`dirs`] gives the default alone while another thread's first look is still under way.
pub(crate) fn dirs_now() -> Vec<PathBuf> {
    now(SHARED.lock().ok().and_then(|shared| shared.as_ref().map(|s| s.folders.clone())))
}

fn now(folders: Option<Folders>) -> Vec<PathBuf> {
    let Some(mut folders) = folders else { return vec![bridge::folder()] };
    folders.refresh();
    folders.dirs().to_vec()
}

/// The folders with those OpenCode's config sets first (for an OpenCode chat's jobs).
pub(crate) fn opencode_first() -> Vec<PathBuf> {
    with_folders(Folders::opencode_first)
}

/// The folders for Claude Code tabs only (default + `.claude.json` + approved `.mcp.json`).
pub(crate) fn claude_dirs() -> Vec<PathBuf> {
    with_folders(Folders::claude_dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_at_start_has_the_folders_no_look_has_found_yet() {
        let scratch = crate::testing::Scratch::created("cs-bridge-folders-now");
        let (default, set) = (scratch.join("default"), scratch.join("set"));
        let file = scratch.join("opencode.json");
        let config = serde_json::json!({"mcp": {"w": {"environment": {"WORKERS_STATE_DIR": set}}}});
        std::fs::write(&file, config.to_string()).unwrap();
        let mut folders = Folders::new(default.clone(), scratch.to_path_buf());
        folders.set_files(vec![(file, Kind::OpenCode)]);
        assert_eq!(now(Some(folders)), [default, set]);
    }
}
