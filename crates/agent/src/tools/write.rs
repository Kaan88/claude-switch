//! Write: a whole file's new text, written through a temporary file and a rename.

use serde_json::{Value, json};

use super::{Context, Handler, Output, Stamp, shown, string};

pub struct Write;

impl Handler for Write {
    fn name(&self) -> &'static str {
        "Write"
    }

    fn description(&self) -> &'static str {
        "Writes a file with the given content, replacing it whole if it exists. file_path is absolute or \
         relative to the working folder; missing folders are made. An existing file must have been read \
         with Read in this session first, and not changed since. Prefer Edit for changes to an existing file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "The file to write"},
                "content": {"type": "string", "description": "The file's whole new text"}
            },
            "required": ["file_path", "content"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        Self::call_checked(cx, input, false)
    }
}

impl Write {
    pub(super) fn call_checked(cx: &Context, input: &serde_json::Map<String, Value>, rule_authorized: bool) -> Output {
        let raw_path = string(input, "file_path").ok_or("file_path is required.")?;
        let path = cx.resolve(raw_path);
        let content = string(input, "content").ok_or("content is required.")?;
        cx.check_write_boundary(rule_authorized, raw_path, &path)?;
        if path.is_dir() {
            return Err(format!("{} is a folder.", shown(&path)));
        }
        let old = match std::fs::read(&path) {
            Ok(old) => Some(old),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Cannot read {}: {e}", shown(&path))),
        };
        // After the read: these bytes are then the ones the agent knows.
        if old.is_some() {
            check_read(cx, &path)?;
        }
        let bytes = if let Some(old) = &old {
            let mut new = if old.contains(&b'\r') && old.windows(2).any(|pair| pair == b"\r\n") {
                content.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                content.to_owned()
            };
            if old.starts_with(b"\xEF\xBB\xBF") && !new.starts_with('\u{feff}') {
                new.insert(0, '\u{feff}');
            }
            new.into_bytes()
        } else {
            content.as_bytes().to_vec()
        };
        cx.check_write_boundary(rule_authorized, raw_path, &path)?;
        cx.before_change(&path)?;
        replace_read(&path, old.as_deref(), &bytes)?;
        cx.after_change(&path, &bytes);
        cx.note_written(&path, &bytes);
        Ok(if old.is_some() {
            format!("Wrote {} ({} lines).", shown(&path), content.lines().count())
        } else {
            format!("Created {} ({} lines).", shown(&path), content.lines().count())
        })
    }
}

/// An existing file may be changed only when it was read in this session and is as it was then.
pub fn check_read(cx: &Context, path: &std::path::Path) -> Result<(), String> {
    match cx.read_stamp(path) {
        None => Err(format!("Read {} first: a file must be read before it is changed.", shown(path))),
        Some(stamp) if Some(stamp) != Stamp::of(path) => Err(changed(path)),
        Some(_) => Ok(()),
    }
}

fn changed(path: &std::path::Path) -> String {
    format!(
        "{} changed since it was read (by someone else, or a command). Read it again before changing it.",
        shown(path)
    )
}

/// Writes `new` when the file is still as the tool read it (`None`: there was none).
pub fn replace_read(path: &std::path::Path, old: Option<&[u8]>, new: &[u8]) -> Result<(), String> {
    let still = || match std::fs::read(path) {
        Ok(now) => Ok(Some(now.as_slice()) == old),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(old.is_none()),
        Err(e) => Err(e),
    };
    if write_atomic_if(path, new, still)? { Ok(()) } else { Err(changed(path)) }
}

/// Writes beside the target and renames over it, so a reader never sees half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    write_atomic_if(path, bytes, || Ok(true)).map(|_| ())
}

/// [`write_atomic`], when `still` says so just before the file is replaced. `false`: it did not.
pub fn write_atomic_if(
    path: &std::path::Path,
    bytes: &[u8],
    still: impl Fn() -> std::io::Result<bool>,
) -> Result<bool, String> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot make the folder {}: {e}", shown(dir)))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> std::io::Result<bool> {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        rename(&tmp, path, still)
    })();
    if !matches!(result, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("Cannot write {}: {e}", shown(path)))
}

/// A rename that tries again for a moment: on Windows a scanner may hold a file just written.
fn rename(
    from: &std::path::Path,
    to: &std::path::Path,
    still: impl Fn() -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    // ERROR_SHARING_VIOLATION: how a held file answers `still`.
    let held = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32);
    let mut tries = 0;
    loop {
        let renamed = match still() {
            Ok(true) => std::fs::rename(from, to),
            Ok(false) => return Ok(false),
            Err(e) => Err(e),
        };
        match renamed {
            Ok(()) => return Ok(true),
            Err(e) if cfg!(windows) && tries < 10 && held(&e) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * tries));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_that_changes_while_its_replacement_is_written_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "a").unwrap();
        let replaced = super::write_atomic_if(&path, b"b", || {
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "asked once the new text is written");
            std::fs::write(&path, "mine").unwrap();
            Ok(false)
        });
        assert_eq!(replaced, Ok(false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing is left beside it");
    }
}

#[cfg(test)]
mod protected_boundary_tests {
    use super::*;
    use crate::rules::Rules;

    #[test]
    fn write_and_edit_share_protected_path_decision_and_recheck_at_write_boundary() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
        std::fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "orig-git").unwrap();
        std::fs::write(dir.path().join(".vscode/tasks.json"), "orig-tasks").unwrap();
        std::fs::write(dir.path().join(".mcp.json"), "{}").unwrap();
        std::fs::write(dir.path().join("src/app.rs"), "fn main() {}\n").unwrap();

        let mut rules = Rules::default();
        rules.auto = true;
        let shared = rules.clone().shared();

        // Authorization and boundary check agree on protected paths.
        let mut cx = Context::new(dir.path().to_path_buf());
        cx.bash_rules = Some(shared);
        cx.note_read(&dir.path().join(".git/config"));
        cx.note_read(&dir.path().join(".vscode/tasks.json"));
        cx.note_read(&dir.path().join(".mcp.json"));
        cx.note_read(&dir.path().join("src/app.rs"));

        // .mcp.json is protected on every platform; .git and .vscode are protected on Windows in auto mode.
        let mcp_write = serde_json::json!({"file_path": ".mcp.json", "content": "bad"});
        assert!(!rules.allows(dir.path(), crate::command_safety::Shell::here(), "Write", &mcp_write));
        assert!(Write::call_checked(&cx, mcp_write.as_object().unwrap(), true).is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap(), "{}");

        let mcp_edit = serde_json::json!({"file_path": ".mcp.json", "old_string": "{}", "new_string": "{\"x\":1}"});
        assert!(!rules.allows(dir.path(), crate::command_safety::Shell::here(), "Edit", &mcp_edit));
        assert!(super::super::Edit::call_checked(&cx, mcp_edit.as_object().unwrap(), true).is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap(), "{}");

        #[cfg(windows)]
        {
            for (rel, orig) in [(".git/config", "orig-git"), (".vscode/tasks.json", "orig-tasks")] {
                let w = serde_json::json!({"file_path": rel, "content": "tampered"});
                assert!(!rules.allows(dir.path(), crate::command_safety::Shell::here(), "Write", &w), "{rel}");
                assert!(Write::call_checked(&cx, w.as_object().unwrap(), true).is_err(), "{rel}");
                let e = serde_json::json!({"file_path": rel, "old_string": orig, "new_string": "tampered"});
                assert!(!rules.allows(dir.path(), crate::command_safety::Shell::here(), "Edit", &e), "{rel}");
                assert!(super::super::Edit::call_checked(&cx, e.as_object().unwrap(), true).is_err(), "{rel}");
                assert_eq!(std::fs::read_to_string(dir.path().join(rel)).unwrap(), orig);
            }
        }

        // Normal project file succeeds for both Write and Edit when rule-authorized.
        let ok_edit = serde_json::json!({"file_path": "src/app.rs", "old_string": "main()", "new_string": "run()"});
        assert!(rules.allows(dir.path(), crate::command_safety::Shell::here(), "Edit", &ok_edit));
        assert!(super::super::Edit::call_checked(&cx, ok_edit.as_object().unwrap(), true).is_ok());
        assert_eq!(std::fs::read_to_string(dir.path().join("src/app.rs")).unwrap(), "fn run() {}\n");
    }
}
