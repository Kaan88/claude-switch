use std::path::{Path, PathBuf};

/// Each session can see its own logs and those below it in the subagent tree.
#[derive(Clone)]
pub(super) struct CaptureSpace {
    root: PathBuf,
    own: PathBuf,
}

impl CaptureSpace {
    pub(super) fn new(scope: &[uuid::Uuid]) -> Self {
        let root = super::capture::root();
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let own = scope.iter().fold(root.clone(), |dir, id| dir.join(format!("session-{id}")));
        Self { root, own }
    }

    pub(super) fn output_dir(&self, root: &Path) -> std::io::Result<PathBuf> {
        let rel = self.own.strip_prefix(&self.root).expect("capture scope is relative to its root");
        let mut dir = root.to_path_buf();
        for part in rel {
            dir.push(part);
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            if !std::fs::symlink_metadata(&dir)?.is_dir() || std::fs::canonicalize(&dir)? != dir {
                return Err(std::io::Error::other("command output scope is not a directory"));
            }
        }
        Ok(dir)
    }

    pub(super) fn resolved(&self) -> Self {
        // The temp root may not have existed when this context was created.
        let root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let own = root.join(self.own.strip_prefix(&self.root).expect("capture scope is relative to its root"));
        Self { root, own }
    }

    pub(super) fn allows(&self, path: &Path, traverse: bool) -> bool {
        !path.starts_with(&self.root) || path.starts_with(&self.own) || (traverse && self.own.starts_with(path))
    }
}
