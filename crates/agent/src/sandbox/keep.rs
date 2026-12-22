//! What stays read-only inside the writable folders on Linux and macOS ([`super::git`]).

use std::path::{Path, PathBuf};

use super::Sandbox;

#[derive(Debug, Default)]
pub(super) struct Kept {
    /// Existing files and folders that a command may not change, with their real paths. None is
    /// inside another.
    pub readonly: Vec<PathBuf>,
    /// The folders above them inside the writable ones: moving one away would let a command put
    /// another in its place.
    pub above: Vec<PathBuf>,
    /// The same places where nothing is yet.
    pub absent: Vec<Absent>,
    /// A place that is, or is reached by, a link.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub link: Option<PathBuf>,
}

#[derive(Debug)]
pub(super) struct Absent {
    pub path: PathBuf,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) enum Kind {
    /// The `.git` of a writable folder that is no repository.
    NoRepository,
    /// The `.git` of a submodule that was not checked out.
    Submodule,
    Hooks,
    Config,
}

/// The outermost writable folder around `path`.
pub(super) fn outermost<'a>(sandbox: &'a Sandbox, path: &Path) -> Option<&'a Path> {
    let around = sandbox.writable.iter().map(PathBuf::as_path).filter(|w| path != *w && path.starts_with(w));
    around.min_by_key(|w| w.components().count())
}

pub(super) fn kept(sandbox: &Sandbox) -> Kept {
    let mut out = Kept::default();
    if !sandbox.protect_git {
        return out;
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for root in &sandbox.writable {
        let places = super::git::places(root);
        let git = places.git.into_iter().map(|p| {
            let kind = if p.parent() == Some(root) { Kind::NoRepository } else { Kind::Submodule };
            (p, kind)
        });
        let hooks = places.hooks.into_iter().map(|p| (p, Kind::Hooks));
        let config = places.config.into_iter().map(|p| (p, Kind::Config));
        for (path, kind) in git.chain(hooks).chain(config) {
            match std::fs::canonicalize(&path) {
                Ok(real) => {
                    if real != path && outermost(sandbox, &path).is_some() {
                        out.link.get_or_insert_with(|| path.clone());
                        found.push(path);
                    }
                    found.push(real);
                }
                // A link that leads nowhere yet.
                Err(_) if path.symlink_metadata().is_ok() => {
                    out.link.get_or_insert_with(|| path.clone());
                    found.push(path);
                }
                Err(_) if outermost(sandbox, &path).is_some() => {
                    if !out.absent.iter().any(|a| a.path == path) {
                        out.absent.push(Absent { path, kind });
                    }
                }
                Err(_) => {}
            }
        }
    }
    found.retain(|p| outermost(sandbox, p).is_some());
    found.sort();
    for path in found {
        // Sorted, so what holds a path came before it.
        if !out.readonly.iter().any(|r| path.starts_with(r)) {
            out.readonly.push(path);
        }
    }
    let readonly = &out.readonly;
    out.absent.retain(|a| !readonly.iter().any(|r| a.path.starts_with(r)));
    for path in out.readonly.iter().chain(out.absent.iter().map(|a| &a.path)) {
        let Some(root) = outermost(sandbox, path) else { continue };
        for folder in path.ancestors().skip(1).take_while(|f| *f != root) {
            if !out.above.iter().any(|a| a == folder) {
                out.above.push(folder.to_path_buf());
            }
        }
    }
    // From the top down.
    out.above.sort();
    out
}
