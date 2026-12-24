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
            let old = std::str::from_utf8(old).map_err(|_| not_utf8(&path))?;
            let mut new = super::edit::with_line_ends_of(old.trim_start_matches('\u{feff}'), content);
            if old.starts_with('\u{feff}') && !new.starts_with('\u{feff}') {
                new.insert(0, '\u{feff}');
            }
            new.into_bytes()
        } else {
            content.as_bytes().to_vec()
        };
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        let names = other_names(&path);
        cx.before_change(&path)?;
        replace_read(&named, &path, &place, &old, &bytes, || {
            cx.check_write_boundary(rule_authorized, raw_path, &named)
        })?;
        cx.after_change(&path, &bytes);
        cx.note_written(&path, &bytes);
        let link = where_it_is(&named, &path)?;
        Ok(if old != There::Nothing {
            format!("Wrote {} ({} lines).{link}{names}", shown(&path), content.lines().count())
        } else {
            format!("Created {} ({} lines).{link}", shown(&path), content.lines().count())
        })
    }
}

/// What to tell the model when the file has other names (hard links): it is replaced, so they keep the
/// text it had. Not refused, since package stores such as pnpm's fill a project's folders this way, and a
/// write in place would change the store and every other project.
pub(super) fn other_names(path: &std::path::Path) -> String {
    let others = match names(path) {
        Some(2) => "another name (a hard link), which keeps".to_owned(),
        Some(n) if n > 2 => format!("{} other names (hard links), which keep", n - 1),
        _ => return String::new(),
    };
    format!(" The file had {others} the text it had before: only this one was changed.")
}

/// How many names the file has.
fn names(path: &std::path::Path) -> Option<u64> {
    #[cfg(unix)]
    return std::fs::metadata(path).ok().map(|meta| std::os::unix::fs::MetadataExt::nlink(&meta));
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        let file = std::fs::File::open(path).ok()?;
        // SAFETY: the handle is open for the call, and the structure is plain data that it fills.
        let (ok, info) = unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            (GetFileInformationByHandle(file.as_raw_handle(), &mut info), info)
        };
        (ok != 0).then_some(u64::from(info.nNumberOfLinks))
    }
}

/// The file that Write and Edit change for `named`: for a link the one it leads to, so that the link
/// stays a link.
pub(super) fn real_file(named: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use crate::path_policy::{link_target, link_target_for_write};
    let Some(real) = link_target(named) else { return Ok(named.to_path_buf()) };
    let there = |path| std::fs::metadata(path).is_ok();
    if link_target_for_write(named).as_deref() != Some(&real)
        || link_target(&real).is_some()
        || (!there(named) && there(&real))
    {
        return Err(format!("{} is a link that leads to no file.", shown(named)));
    }
    Ok(real)
}

/// After a write through the link `named`: what to add to the result when the link does not lead to the
/// file written, `path`. The file stays, since by now it may be someone else's.
pub(super) fn where_it_is(named: &std::path::Path, path: &std::path::Path) -> Output {
    let there = |path| std::fs::metadata(path).is_ok();
    if named == path {
        return Ok(String::new());
    }
    let leads = match (std::fs::canonicalize(named), std::fs::canonicalize(path)) {
        (Ok(a), Ok(b)) => a == b,
        // Some drives do not say where a file really is.
        _ => there(named) && there(path),
    };
    if leads {
        Ok(String::new())
    } else if there(path) {
        Ok(format!(" The link {} does not lead to this file: use the file's own path.", shown(named)))
    } else {
        Err(format!(
            "{} was written through the link {}, but could not be found afterwards. Look whether it is there before \
             going on.",
            shown(path),
            shown(named)
        ))
    }
}

/// Why a file that is no UTF-8 text is not changed, and how to go on.
pub(super) fn not_utf8(path: &std::path::Path) -> String {
    format!(
        "{} is not UTF-8 text, and Read shows some of its letters wrong, so it was not changed. {}",
        shown(path),
        own_encoding()
    )
}

pub(super) const INTO_A_COPY: &str = "Convert it to UTF-8 with a command, into a copy, because Undo does not cover \
                                      commands, and read that copy";

/// How to go on with a file that is no UTF-8 text.
pub(super) fn own_encoding() -> String {
    format!(
        "{INTO_A_COPY}; or write the file in its own encoding with a command. For Windows-1254, for example: {}",
        convert_example(super::bash::shell_name())
    )
}

/// PowerShell 7 reads a file as UTF-8 when it is told nothing else, and its letters are then lost.
fn convert_example(shell: &str) -> &'static str {
    match shell {
        s if s.starts_with("PowerShell") => {
            "Get-Content -Encoding 1254 film.srt | Set-Content -Encoding utf8 film.utf8.srt"
        }
        // Its commands take no number, and `Default` is the encoding of the system, often another.
        s if s.starts_with("Windows PowerShell") => {
            "[IO.File]::WriteAllText(\"$PWD\\film.utf8.srt\", [IO.File]::ReadAllText(\"$PWD\\film.srt\", \
             [Text.Encoding]::GetEncoding(1254)))"
        }
        _ => "iconv -f WINDOWS-1254 -t UTF-8 film.srt > film.utf8.srt",
    }
}

/// An existing file may be changed only when it was read in this session and is as it was then.
pub fn check_read(cx: &Context, path: &std::path::Path) -> Result<(), String> {
    match cx.read_stamp(path) {
        None => Err(format!("Read {} first: a file must be read before it is changed.", shown(path))),
        Some(stamp) if !stamp.like(Stamp::of(path)) => Err(changed(path)),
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
        There::File(ref bytes) => {
            check_read(cx, path)?;
            // A save may leave the size and the time as they were.
            if !cx.read_stamp(path).is_some_and(|stamp| stamp.held(bytes)) {
                return Err(changed(path));
            }
        }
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
    fn the_example_for_another_encoding_names_it() {
        for (shell, encoding) in [
            ("PowerShell 7 (pwsh)", "Get-Content -Encoding 1254 film.srt | Set-Content -Encoding utf8 film.utf8.srt"),
            ("Windows PowerShell 5.1", "\"$PWD\\film.srt\", [Text.Encoding]::GetEncoding(1254)"),
            ("bash", "-f WINDOWS-1254"),
        ] {
            assert!(super::convert_example(shell).contains(encoding), "{shell}");
        }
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
            // Like /var on macOS, an ancestor of the granted directory can be a link.
            #[cfg(unix)]
            let extra = {
                let alias = dir.path().join("alias");
                std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
                alias.join("extra")
            };
            let f = extra.join("f.txt");
            std::fs::write(&f, "text").unwrap();
            let mut rules = Rules::default();
            let granted = rules.add_allowed_folder_with_env(&extra, &crate::path_policy::EnvView::process()).unwrap();
            assert!(crate::path_policy::paths_equal(&granted.canonicalize().unwrap(), &extra.canonicalize().unwrap()));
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

    #[cfg(unix)]
    #[test]
    fn a_folder_grant_does_not_follow_a_redirected_link() {
        use crate::path_policy::EnvView;
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        let other = dir.path().join("other");
        let link = dir.path().join("link");
        for folder in [&approved, &other] {
            std::fs::create_dir(folder).unwrap();
        }
        std::os::unix::fs::symlink(&approved, &link).unwrap();
        let mut rules = Rules::default();
        let saved = rules.add_allowed_folder_with_env(&link, &EnvView::process()).unwrap();
        let mut cx = Context::new(dir.path().join("work"));
        std::fs::create_dir(&cx.cwd).unwrap();
        cx.bash_rules = Some(rules.shared());
        let path = link.join("file");
        let check = || cx.check_write_boundary(true, path.to_str().unwrap(), &path);
        check().unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(check().is_err());
        std::fs::remove_dir(&approved).unwrap();
        std::os::unix::fs::symlink(&other, &approved).unwrap();
        assert!(Rules::default().add_saved_folder(&saved).is_none());
    }

    /// In Edits, Sandbox and "Allow all tools" a link is as good as what it leads to: written without a
    /// question inside the folder, and asked about where it leads out or to a protected file.
    #[test]
    fn a_link_is_written_or_asked_about_and_never_only_refused() {
        use crate::undo::tests::file_link;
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
        let own = |file: &str| file.split('/').collect::<std::path::PathBuf>();
        if !file_link(&cwd.join("in"), &own("src/a.txt")) {
            return;
        }
        file_link(&cwd.join("away"), &out.join("o.txt"));
        file_link(&cwd.join("tasks"), &own(".vscode/tasks.json"));
        // Its own name counts too: what it holds is what the project's settings say.
        file_link(&cwd.join(".mcp.json"), &own("src/a.txt"));
        file_link(&cwd.join("nowhere"), &own("src/none.txt"));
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
                // Its card names the file that changes.
                let why = rules.card_reason(&cwd, shell, "Write", &input).unwrap();
                let real = crate::path_policy::resolve_path(&cwd, &cwd.join(name));
                assert!(why.contains(&real.display().to_string()), "{mode} {name}: {why}");
                cx.note_read(&cwd.join(name));
                let done = Write::call_checked(&cx, input.as_object().unwrap(), true);
                assert_eq!(done.is_ok(), runs, "{mode} {name}: {done:?}");
            }
            assert_eq!(std::fs::read_to_string(cwd.join("src/a.txt")).unwrap(), "agent");
            assert!(std::fs::symlink_metadata(cwd.join("in")).unwrap().is_symlink());
            std::fs::write(cwd.join("src/a.txt"), "text").unwrap();
            let plain = serde_json::json!({"file_path": "src/a.txt", "content": "agent"});
            assert_eq!(rules.card_reason(&cwd, crate::command_safety::Shell::here(), "Write", &plain), None);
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
