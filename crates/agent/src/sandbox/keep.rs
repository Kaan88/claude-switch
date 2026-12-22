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
    /// The folders above all these, up to the outermost root; one root inside another is among them.
    /// Moving one away would let a command put another in its place, or change what is in it there.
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

/// The root that `path` is in, the innermost where one is inside another.
pub(super) fn innermost<'a>(roots: &'a [PathBuf], path: &Path) -> Option<&'a Path> {
    let around = roots.iter().map(PathBuf::as_path).filter(|r| path != *r && path.starts_with(r));
    around.max_by_key(|r| r.components().count())
}

/// Where `path` leads through all links, also where nothing is yet. `None` for links in a circle.
fn leads_to(path: &Path, links: usize) -> Option<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Some(real);
    }
    let folder = leads_to(path.parent()?, links)?;
    let here = folder.join(path.file_name()?);
    match std::fs::read_link(&here) {
        Ok(to) => leads_to(&crate::path_policy::normalize_lexical(&folder.join(to)), links.checked_sub(1)?),
        Err(_) => Some(here),
    }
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
        places.extend(found.git.iter().cloned().chain(found.protected));
        // Those that each repository names, with the root's own: it may have none yet.
        let trees = found.git.iter().filter_map(|git| git.parent()).chain([root.as_path()]);
        for tree in trees.collect::<std::collections::BTreeSet<_>>() {
            let git = super::git::places(tree);
            places.extend(git.git.into_iter().chain(git.hooks).chain(git.config));
        }
    }
    let inside = |path: &Path| innermost(&out.roots, path);
    let mut readonly = Vec::new();
    // Each as it is named and where that leads: Git follows links, also to a file that is made later.
    let named = places.into_iter().flat_map(|path| [leads_to(&path, 40).filter(|real| *real != path), Some(path)]);
    for path in named.flatten() {
        if path.symlink_metadata().is_ok() {
            readonly.push(path);
        } else if let Some(root) = inside(&path) {
            // The topmost folder that is missing: made with another name it would become this one.
            let missing = path.ancestors().take_while(|p| *p != root && p.symlink_metadata().is_err()).last();
            out.absent.push(missing.unwrap_or(&path).to_path_buf());
        }
    }
    readonly.retain(|p| inside(p).is_some());
    readonly.sort();
    for path in readonly {
        // Sorted, so what holds a path came before it. A root inside a kept folder is writable again,
        // so what is in that root stays by itself.
        if !out.readonly.iter().any(|r| path.starts_with(r) && inside(r) == inside(&path)) {
            out.readonly.push(path);
        }
    }
    out.absent.sort();
    out.absent.dedup();
    out.absent.retain(|a| !out.readonly.iter().any(|r| a.starts_with(r) && inside(r) == inside(a)));
    if out.readonly.len() + out.absent.len() > MAX_PLACES {
        return Err("it holds too many repositories and protected files".into());
    }
    let mut above = Vec::new();
    for path in out.readonly.iter().chain(&out.absent) {
        above.extend(path.ancestors().skip(1).take_while(|f| inside(f).is_some()).map(Path::to_path_buf));
    }
    above.sort();
    above.dedup();
    out.above = above;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_that_is_between_two_projects_stays_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().canonicalize().unwrap().join("main");
        let work = main.join("packages/app");
        std::fs::create_dir_all(&work).unwrap();
        let sandbox = Sandbox::for_folder_with_extra(&work, false, std::slice::from_ref(&main)).guarding(true);
        let above = kept(&sandbox).unwrap().above;
        for folder in [main.join("packages"), work] {
            assert!(above.contains(&folder), "{}: {above:?}", folder.display());
        }
    }
}
