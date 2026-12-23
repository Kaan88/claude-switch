//! Write: a whole file's new text, written through a temporary file and a rename.

use serde_json::{Value, json};

use super::{Context, Handler, Output, Stamp, shown, string};
use crate::undo::{Place, There, there};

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
        let named = cx.resolve(raw_path);
        let content = string(input, "content").ok_or("content is required.")?;
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        let path = real_file(&named)?;
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_dir() {
                return Err(format!("{} is a folder.", shown(&path)));
            }
            if !meta.is_file() {
                return Err(format!("{} is not a regular file.", shown(&path)));
            }
            check_read(cx, &path)?;
        }
        let place = Place::of(&path);
        let old = read_now(cx, &path, &place)?;
        let bytes = if let There::File(old) = &old {
            if std::str::from_utf8(old).is_err() {
                return Err(not_utf8(&path));
            }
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
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        cx.before_change(&path)?;
        replace_read(&named, &path, &place, &old, &bytes, || {
            cx.check_write_boundary(rule_authorized, raw_path, &named)
        })?;
        cx.after_change(&path, &bytes);
        cx.note_written(&path, &bytes);
        Ok(if old != There::Nothing {
            format!("Wrote {} ({} lines).", shown(&path), content.lines().count())
        } else {
            format!("Created {} ({} lines).", shown(&path), content.lines().count())
        })
    }
}

/// The file that Write and Edit change for `named`: for a link the one it leads to, so that the link
/// stays a link.
pub(super) fn real_file(named: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use crate::path_policy::link_target;
    let Some(real) = link_target(named) else { return Ok(named.to_path_buf()) };
    if link_target(&real).is_some() {
        return Err(format!("{} is a link that leads to no file.", shown(named)));
    }
    Ok(real)
}

/// Why a file that is no UTF-8 text is not changed, and how to go on.
pub(super) fn not_utf8(path: &std::path::Path) -> String {
    format!(
        "{} is not UTF-8 text, and Read shows some of its letters wrong, so it was not changed. Convert it to UTF-8 \
         with a command first and read it again, or write it in its own encoding (such as Windows-1254) with a command.",
        shown(path)
    )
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

/// The file a tool is about to change, when it is one the agent has read.
pub(super) fn read_now(cx: &Context, path: &std::path::Path, place: &Place) -> Result<There, String> {
    let now = there(path, place).map_err(|e| format!("Cannot read {}: {e}", shown(path)))?;
    match now {
        // After the read: these bytes are then the ones the agent knows.
        There::File(_) => check_read(cx, path)?,
        There::Other => return Err(changed(path)),
        There::Nothing => {}
    }
    Ok(now)
}

/// Writes `new` when the file is still as the tool read it, in the same place, `named` still leads to
/// it, and `allowed` agrees.
pub(super) fn replace_read(
    named: &std::path::Path,
    path: &std::path::Path,
    place: &Place,
    old: &There,
    new: &[u8],
    allowed: impl Fn() -> Output,
) -> Result<(), String> {
    let still = || {
        allowed().map_err(std::io::Error::other)?;
        Ok(real_file(named).is_ok_and(|now| now == path) && there(path, place)? == *old)
    };
    if write_atomic_if(path, new, still)? { Ok(()) } else { Err(changed(path)) }
}

/// Writes beside the target and renames over it, so a reader never sees half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    write_atomic_if(path, bytes, || Ok(true)).map(|_| ())
}

/// [`write_atomic`], when `still` says so before anything is written and again just before the file is
/// replaced. `false`: it did not.
pub fn write_atomic_if(
    path: &std::path::Path,
    bytes: &[u8],
    still: impl Fn() -> std::io::Result<bool>,
) -> Result<bool, String> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    match still() {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        // Asked again below.
        Err(e) if held(&e) => {}
        Err(e) => return Err(format!("Cannot write {}: {e}", shown(path))),
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot make the folder {}: {e}", shown(dir)))?;
    // Where it leads now, so that the temporary file is found again when a link changes.
    let real = std::fs::canonicalize(dir);
    let dir = real.as_deref().unwrap_or(dir);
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

/// On Windows another program may hold a file for a moment.
fn held(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION: how a held file answers a read.
    cfg!(windows) && (e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32))
}

/// A rename that tries again for a moment: on Windows a scanner may hold a file just written.
fn rename(
    from: &std::path::Path,
    to: &std::path::Path,
    still: impl Fn() -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let mut tries = 0;
    loop {
        let renamed = match still() {
            Ok(true) => std::fs::rename(from, to),
            Ok(false) => return Ok(false),
            Err(e) => Err(e),
        };
        match renamed {
            Ok(()) => return Ok(true),
            Err(e) if tries < 10 && held(&e) => {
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
        let asked = std::cell::RefCell::new(Vec::new());
        let replaced = super::write_atomic_if(&path, b"b", || {
            asked.borrow_mut().push(std::fs::read_dir(dir.path()).unwrap().count());
            if asked.borrow().len() == 1 {
                return Ok(true);
            }
            std::fs::write(&path, "mine").unwrap();
            Ok(false)
        });
        assert_eq!(asked.into_inner(), [1, 2], "asked first, and once the new text is written");
        assert_eq!(replaced, Ok(false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing is left beside it");
    }

    #[test]
    fn no_folder_is_made_for_a_file_that_may_not_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("f.txt");
        assert_eq!(super::write_atomic_if(&path, b"b", || Ok(false)), Ok(false));
        super::write_atomic_if(&path, b"b", || Err(std::io::Error::other("not allowed"))).unwrap_err();
        assert!(!dir.path().join("new").exists());
    }
}

#[cfg(test)]
mod protected_boundary_tests {
    use super::*;
    use crate::rules::Rules;

    #[test]
    fn a_folder_that_is_no_longer_allowed_while_a_tool_writes_is_not_written_to() {
        for edit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (cwd, extra) = (dir.path().join("cwd"), dir.path().join("extra"));
            std::fs::create_dir(&cwd).unwrap();
            std::fs::create_dir(&extra).unwrap();
            let f = extra.join("f.txt");
            std::fs::write(&f, "text").unwrap();
            let mut rules = Rules::default();
            rules.allowed_folders.push(extra);
            let shared = rules.shared();
            let undo = std::sync::Arc::new(crate::undo::Undo::open(dir.path().join("u")));
            let live = shared.clone();
            let mut cx = Context::new(cwd).with_undo(undo.clone());
            cx.bash_rules = Some(shared);
            cx.set_anchor(Some("A".into()));
            cx.note_read(&f);
            let input =
                serde_json::json!({"file_path": f, "content": "agent", "old_string": "text", "new_string": "agent"});
            let input = input.as_object().unwrap();
            let write = || {
                if edit {
                    super::super::Edit::call_checked(&cx, input, true)
                } else {
                    Write::call_checked(&cx, input, true)
                }
            };
            write().expect("allowed until the folder goes");
            std::fs::write(&f, "text").unwrap();
            cx.note_read(&f);
            *undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| live.write().unwrap().allowed_folders.clear()));
            assert!(write().unwrap_err().contains("outside the working folder"));
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "text", "edit: {edit}");
        }
    }

    /// In Edits, Sandbox and "Allow all tools" a link is as good as what it leads to: written without a
    /// question inside the folder, and asked about where it leads out or to a protected file.
    #[cfg(unix)]
    #[test]
    fn a_link_is_written_or_asked_about_and_never_only_refused() {
        use std::os::unix::fs::symlink;
        // Elsewhere than the temporary folder, where these modes may write.
        let program = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(program.parent().unwrap()).unwrap();
        let (cwd, out) = (dir.path().join("cwd"), dir.path().join("out"));
        for folder in [cwd.join(".vscode"), cwd.join("src"), out.clone()] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for file in [cwd.join("src/a.txt"), cwd.join(".vscode/tasks.json"), out.join("o.txt")] {
            std::fs::write(file, "text").unwrap();
        }
        symlink("src/a.txt", cwd.join("in")).unwrap();
        symlink(out.join("o.txt"), cwd.join("away")).unwrap();
        symlink(".vscode/tasks.json", cwd.join("tasks")).unwrap();
        // Its own name counts too: what it holds is what the project's settings say.
        symlink("src/a.txt", cwd.join(".mcp.json")).unwrap();
        symlink("src/none.txt", cwd.join("nowhere")).unwrap();
        for mode in 0..3 {
            let mut rules = Rules::default();
            (rules.folder_edits, rules.auto, rules.all_tools) = (mode == 0, mode == 1, mode == 2);
            let mut cx = Context::new(cwd.clone());
            cx.bash_rules = Some(rules.clone().shared());
            for (name, runs) in
                [("in", true), ("away", false), ("tasks", false), (".mcp.json", false), ("nowhere", false)]
            {
                let shell = crate::command_safety::Shell::here();
                let input = serde_json::json!({"file_path": name, "content": "agent"});
                assert_eq!(rules.allows(&cwd, shell, "Write", &input), runs, "{mode} {name}");
                assert_eq!(rules.ask_reason(&cwd, shell, "Write", &input).is_none(), runs, "{mode} {name}");
                cx.note_read(&cwd.join(name));
                let done = Write::call_checked(&cx, input.as_object().unwrap(), true);
                assert_eq!(done.is_ok(), runs, "{mode} {name}: {done:?}");
            }
            assert_eq!(std::fs::read_to_string(cwd.join("src/a.txt")).unwrap(), "agent");
            assert!(std::fs::symlink_metadata(cwd.join("in")).unwrap().is_symlink());
            std::fs::write(cwd.join("src/a.txt"), "text").unwrap();
        }
        assert_eq!(std::fs::read_to_string(out.join("o.txt")).unwrap(), "text");
    }

    /// Nothing of a file the agent has not read is loaded.
    #[cfg(windows)]
    #[test]
    fn a_file_that_was_not_read_is_refused_before_it_is_opened() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(&f, "text").unwrap();
        let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        let cx = Context::new(dir.path().to_path_buf());
        let input =
            serde_json::json!({"file_path": f, "content": "agent", "old_string": "text", "new_string": "agent"});
        let input = input.as_object().unwrap();
        for out in [Write.call(&cx, input), super::super::Edit.call(&cx, input)] {
            let why = out.unwrap_err();
            assert!(why.contains("must be read before it is changed"), "{why}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_and_not_waited_for() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("pipe");
        let name = std::ffi::CString::new(f.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a C string that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (done, answered) = std::sync::mpsc::channel();
        let cx = Context::new(dir.path().to_path_buf());
        std::thread::spawn(move || {
            let input = serde_json::json!({"file_path": f, "content": "agent"});
            let _ = done.send(Write.call(&cx, input.as_object().unwrap()));
        });
        let out = answered.recv_timeout(std::time::Duration::from_secs(10)).expect("waited for the pipe");
        assert!(out.unwrap_err().contains("not a regular file"));
    }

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
