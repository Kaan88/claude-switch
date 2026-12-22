//! What stays read-only inside the writable folders on Linux and macOS: what the Write tool
//! protects, and what Git takes commands from ([`super::git`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{Sandbox, scan};

/// More would not fit on the command line of the Mac's sandbox.
const MAX_PLACES: usize = 512;
const FRESH: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub(super) struct Kept {
    /// The writable folders these are in, a folder before those inside it. The temporary folders
    /// and the build caches the user allowed are not among them.
    pub roots: Vec<PathBuf>,
    /// Existing files and folders that a command may not change. For a link both itself and where
    /// it leads. None is inside another.
    pub readonly: Vec<PathBuf>,
    /// Places where nothing is yet and nothing may come.
    pub absent: Vec<PathBuf>,
    /// The folders above all these, below the roots. Moving one away would let a command put
    /// another in its place.
    pub above: Vec<PathBuf>,
}

/// The last whole look at a folder. A repository made since is new to Switch, which says so before
/// Git runs outside ([`super::trust`]).
static LOOKS: Mutex<Option<HashMap<PathBuf, (Instant, scan::Found)>>> = Mutex::new(None);

fn look(root: &Path) -> Result<scan::Found, String> {
    let held = || LOOKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, found)) = held().as_ref().and_then(|l| l.get(root))
        && at.elapsed() < FRESH
    {
        return Ok(found.clone());
    }
    let found = scan::look(root).map_err(|why| format!("what is protected in it could not be found: {why}"))?;
    let mut held = held();
    let looks = held.get_or_insert_default();
    looks.retain(|_, (at, _)| at.elapsed() < FRESH);
    looks.insert(root.to_path_buf(), (Instant::now(), found.clone()));
    Ok(found)
}

pub(super) fn kept(sandbox: &Sandbox) -> Result<Kept, String> {
    let mut out = Kept::default();
    if !sandbox.guarded {
        return Ok(out);
    }
    out.roots = sandbox.guarded_roots();
    let mut places: Vec<PathBuf> = Vec::new();
    for root in &out.roots {
        let found = look(root)?;
        places.extend(crate::path_policy::PROTECTED_NAMES.iter().map(|name| root.join(name)));
        places.extend(found.git.into_iter().chain(found.protected));
        let git = super::git::places(root);
        places.extend(git.git.into_iter().chain(git.hooks).chain(git.config));
    }
    let inside = |path: &Path| out.roots.iter().find(|r| path != r.as_path() && path.starts_with(r));
    let mut readonly = Vec::new();
    for path in places {
        if let Ok(real) = std::fs::canonicalize(&path) {
            readonly.push(real);
            readonly.push(path);
        } else if path.symlink_metadata().is_ok() {
            readonly.push(path);
        } else if let Some(root) = inside(&path) {
            // The topmost folder that is missing: made with another name it would become this one.
            let missing = path.ancestors().take_while(|p| p != root && p.symlink_metadata().is_err()).last();
            out.absent.push(missing.unwrap_or(&path).to_path_buf());
        }
    }
    readonly.retain(|p| inside(p).is_some());
    readonly.sort();
    for path in readonly {
        // Sorted, so what holds a path came before it.
        if !out.readonly.iter().any(|r| path.starts_with(r)) {
            out.readonly.push(path);
        }
    }
    out.absent.sort();
    out.absent.dedup();
    out.absent.retain(|a| !out.readonly.iter().any(|r| a.starts_with(r)));
    if out.readonly.len() + out.absent.len() > MAX_PLACES {
        return Err("it holds too many repositories and protected files".into());
    }
    let mut above = Vec::new();
    for path in out.readonly.iter().chain(&out.absent) {
        let folders = path.ancestors().skip(1);
        above.extend(folders.take_while(|f| inside(f).is_some()).map(Path::to_path_buf));
    }
    above.sort();
    above.dedup();
    out.above = above;
    Ok(out)
}
