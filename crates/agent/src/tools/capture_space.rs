use std::path::{Path, PathBuf};

/// A history can be copied to another account with the same transcript id.
/// Keep its output keyed by the local file, and give in-memory sessions a fresh scope.
pub(crate) fn session_scope(history: Option<&Path>) -> Vec<uuid::Uuid> {
    let id = history.map_or_else(uuid::Uuid::new_v4, |path| {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let digest = ring::digest::digest(&ring::digest::SHA256, path.as_os_str().as_encoded_bytes());
        uuid::Uuid::from_bytes(digest.as_ref()[..16].try_into().expect("SHA-256 digest is 32 bytes"))
    });
    vec![id]
}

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

    pub(super) fn output_path(&self, root: &Path) -> PathBuf {
        root.join(self.own.strip_prefix(&self.root).expect("capture scope is relative to its root"))
    }

    pub(super) fn resolved(&self) -> Self {
        // The cache root may not have existed when this context was created.
        let root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let own = root.join(self.own.strip_prefix(&self.root).expect("capture scope is relative to its root"));
        Self { root, own }
    }

    pub(super) fn is_command_log(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("bash-") && super::capture_budget::name_is_capture(name))
            && path.components().any(|part| {
                part.as_os_str()
                    .to_str()
                    .is_some_and(|name| name.to_ascii_lowercase().starts_with(super::capture::OUTPUT_DIR))
            })
    }

    pub(super) fn allows(&self, path: &Path, traverse: bool) -> bool {
        // Immutable ledger pages require BashOutput's current session masks.
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("ledger-") && super::capture_budget::name_is_capture(&lower)
        }) {
            return false;
        }
        if path.starts_with(&self.root) {
            return path.starts_with(&self.own) || (traverse && self.own.starts_with(path));
        }
        // Older builds put the same store in any TMPDIR. Its name identifies it
        // even if its parent is neither this process's temp directory nor its cache.
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            if part.as_os_str().to_str().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name == super::capture::OUTPUT_DIR
                    || name.strip_prefix("claude-switch-output-").is_some_and(|id| {
                        id.parse::<u32>().is_ok()
                            || id
                                .strip_prefix("s-1-")
                                .is_some_and(|sid| sid.split('-').all(|n| n.parse::<u64>().is_ok()))
                    })
            }) {
                let own = self.own.strip_prefix(&self.root).expect("capture scope is relative to its root");
                let relative = parts.as_path();
                return relative.starts_with(own) || (traverse && own.starts_with(relative));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_transcripts_and_in_memory_sessions_have_different_output_scopes() {
        let account_one = Path::new("account-one/same-id.jsonl");
        let account_two = Path::new("account-two/same-id.jsonl");
        assert_ne!(session_scope(Some(account_one)), session_scope(Some(account_two)));
        assert_eq!(session_scope(Some(account_one)), session_scope(Some(account_one)));
        assert_ne!(session_scope(None), session_scope(None));
    }
}
#[test]
fn a_foreign_temporary_capture_root_is_private() {
    let space = CaptureSpace::new(&[uuid::Uuid::new_v4()]).resolved();
    for name in ["claude-switch-output", "claude-switch-output-1000"] {
        let path = Path::new("another-temp-directory").join(name).join("test.log");
        assert!(!space.allows(&path, false));
        let own = space.own.strip_prefix(&space.root).unwrap();
        assert!(space.allows(&path.parent().unwrap().join(own).join("test.log"), false));
    }
    assert!(space.allows(&space.own.join("test.log"), false));
    assert!(!super::capture::root().starts_with(std::env::temp_dir()));
}

#[test]
fn the_cache_does_not_depend_on_process_folder_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "tools::capture_space::cache_location_fixture", "--ignored"]);
    child.env("CS_EXPECTED_CAPTURE_CACHE", super::capture::root());
    for name in ["TMPDIR", "TEMP", "TMP", "HOME", "USERPROFILE", "LOCALAPPDATA", "XDG_CACHE_HOME"] {
        child.env(name, temp.path());
    }
    assert!(child.status().unwrap().success());
}

#[test]
#[ignore = "invoked by the cache location test"]
fn cache_location_fixture() {
    assert_eq!(super::capture::root(), PathBuf::from(std::env::var_os("CS_EXPECTED_CAPTURE_CACHE").unwrap()));
}
