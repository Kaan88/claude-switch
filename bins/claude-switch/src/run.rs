//! Running a [`Launch`]: the one place that starts a process. A later step puts terminal tabs
//! inside the window; then the `Place::Terminal` arm of [`run`] hands the launch to the tab strip
//! instead of an external terminal, and nothing else changes.
//!
//! - `Place::Detached`: the program alone, with no console window (`CREATE_NO_WINDOW`), not
//!   waited for. A launch that hands a session to the desktop app (`claude --desktop ...`) is the
//!   exception: the CLI refuses that without a terminal, so it runs in a pseudo-terminal nobody
//!   sees ([`needs_terminal`], [`run_unseen`]).
//! - `Place::Terminal`: launch directly in a new console, never through a shell's `start`.
//!
//! The launch's `env` and `env_remove` are applied to the child in both cases. Arguments are
//! passed one by one to [`Command`]; no command line is built by joining strings.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use claude_switch_core::{Launch, Place};

/// Starts the launch and returns once the process exists. Errors are the system's.
pub fn run(launch: &Launch) -> io::Result<()> {
    run_checked(launch, native_program, || Ok(()))
}

pub fn run_checked(
    launch: &Launch,
    resolve_native: impl FnOnce(&Path) -> io::Result<PathBuf>,
    before_spawn: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if needs_terminal(launch) {
        return Err(io::Error::other("Desktop handoff requires a worker"));
    }
    #[cfg(windows)]
    let desktop_guard = if claude_switch_core::launch::is_desktop_request(launch) {
        Some(claude_switch_core::launch::guard_desktop_exe().map_err(io::Error::other)?)
    } else if launch.place == Place::Detached
        && launch.program.file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case("Claude.exe") || name.eq_ignore_ascii_case("claude-desktop.exe")
        })
    {
        return Err(io::Error::other("Claude Desktop requires a verified installation request."));
    } else {
        None
    };
    #[cfg(windows)]
    let program = match &desktop_guard {
        Some(guard) => guard.program().to_owned(),
        None => resolve_native(&launch.program)?,
    };
    #[cfg(not(windows))]
    let program = resolve_native(&launch.program)?;
    let own_guard = crate::cc_update::own::guard_spawn(&program)?;
    let mut cmd = if let Some(exec) = own_guard.as_ref().and_then(|g| g.exec_path()) {
        command_for_exec(launch, exec, &program)
    } else {
        command_for(launch, &program)
    };
    if launch.place == Place::Detached {
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    }
    before_spawn()?;
    cmd.spawn().map(drop)
}

pub fn needs_desktop_worker(launch: &Launch) -> bool {
    #[cfg(windows)]
    if claude_switch_core::launch::is_desktop_request(launch) {
        return true;
    }
    needs_terminal(launch)
}

/// A detached launch the CLI only does with a terminal: `--desktop` ends at once with "can't run
/// non-interactively" when its output is not one.
pub fn needs_terminal(launch: &Launch) -> bool {
    launch.place == Place::Detached && launch.args.iter().any(|a| a == "--desktop")
}

pub fn run_unseen(
    launch: &Launch,
    resolve_native: impl FnOnce(&Path) -> io::Result<PathBuf>,
    cancelled: impl Fn() -> bool,
    before_spawn: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    // Started on first use, which is right after the spawn, as the wait always counted.
    let start = std::cell::OnceCell::new();
    run_unseen_timed(launch, resolve_native, cancelled, before_spawn, || start.get_or_init(Instant::now).elapsed())
}

/// [`run_unseen`] with the time since the program started as `elapsed` (first asked right after
/// the spawn), which ends the wait at 30 seconds.
fn run_unseen_timed(
    launch: &Launch,
    resolve_native: impl FnOnce(&Path) -> io::Result<PathBuf>,
    cancelled: impl Fn() -> bool,
    before_spawn: impl FnOnce() -> io::Result<()>,
    elapsed: impl Fn() -> Duration,
) -> io::Result<()> {
    let mut launch = launch.clone();
    launch.program = resolve_native(&launch.program)?;
    let _own_guard = crate::cc_update::own::guard_spawn(&launch.program)?;
    let command = crate::term::command_with_exec(&launch, _own_guard.as_ref().and_then(|g| g.exec_path()));
    before_spawn()?;
    let mut pty = mdshared_pty::Pty::spawn(&command, 200, 30, || {})?;
    let mut printed = Vec::new();
    let collect = |printed: &mut Vec<u8>, output: Vec<u8>| {
        const CAP: usize = 8 * 1024;
        let output = &output[output.len().saturating_sub(CAP)..];
        let remove = (printed.len() + output.len()).saturating_sub(CAP);
        printed.drain(..remove);
        printed.extend_from_slice(output);
    };
    wait_for_handoff(
        elapsed,
        cancelled,
        || {
            collect(&mut printed, pty.take_output());
            let exit = pty.exit()?;
            collect(&mut printed, pty.take_output());
            let said = plain_text(&printed);
            Some(if exit.success() {
                Ok(())
            } else if said.is_empty() {
                Err(io::Error::other("The Claude Code CLI ended with an error and said nothing."))
            } else {
                Err(io::Error::other(said))
            })
        },
        || std::thread::sleep(Duration::from_millis(50)),
    )
}

fn wait_for_handoff(
    elapsed: impl Fn() -> Duration,
    cancelled: impl Fn() -> bool,
    mut poll: impl FnMut() -> Option<io::Result<()>>,
    mut pause: impl FnMut(),
) -> io::Result<()> {
    const LIMIT: Duration = Duration::from_secs(30);
    while elapsed() < LIMIT && !cancelled() {
        if let Some(result) = poll() {
            return result;
        }
        pause();
    }
    Err(if cancelled() {
        io::Error::new(io::ErrorKind::Interrupted, "Desktop handoff was cancelled.")
    } else {
        io::Error::new(io::ErrorKind::TimedOut, "Desktop handoff timed out after 30 seconds.")
    })
}

/// What a terminal's output says as one line: escape sequences and control characters removed,
/// runs of white space made one space.
pub fn plain_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '' {
            match chars.next() {
                // CSI: parameters, then one final character.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '' {
                            break;
                        }
                        if c == '' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
fn command(launch: &Launch, path: &OsString, pathext: &OsString) -> io::Result<Command> {
    let _ = pathext;
    Ok(command_for(launch, &native_on_path(&launch.program, path)?))
}

/// The program to start for `program`: Claude Code uses Switch's own checked copy
/// when that is selected (`cc_update::own`); anything else is looked up on the PATH.
pub fn native_program(program: &Path) -> io::Result<PathBuf> {
    if let Some(own) = crate::cc_update::own::program_for(program) {
        return own;
    }
    native_on_path(program, &std::env::var_os("PATH").unwrap_or_default())
}

/// Blocking variant of [`native_program`] for background worker threads.
pub fn native_program_worker(program: &Path) -> io::Result<PathBuf> {
    if let Some(own) = crate::cc_update::own::program_for_worker(program) {
        return own;
    }
    native_on_path(program, &std::env::var_os("PATH").unwrap_or_default())
}

/// Windows: only an `.exe` (a batch file would go through `cmd.exe`, which reparses the
/// arguments). Elsewhere the system starts any executable file with its arguments as given, a
/// script with a `#!` line too, so an executable regular file counts.
fn native_on_path(program: &Path, path: &OsString) -> io::Result<PathBuf> {
    #[cfg(windows)]
    let found = {
        let native = |p: &Path| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if program.is_absolute() {
            (native(program) && program.is_file()).then(|| program.to_owned())
        } else if program.extension().is_none() || native(program) {
            resolve(program, path, &".EXE".into())
        } else {
            None
        }
    };
    #[cfg(not(windows))]
    let found = if program.is_absolute() {
        executable(program).then(|| program.to_owned())
    } else if program.components().count() == 1 && !program.as_os_str().is_empty() {
        std::env::split_paths(path).filter(|dir| dir.is_absolute()).map(|dir| dir.join(program)).find(|p| executable(p))
    } else {
        None
    };
    found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, not_native_text(program)))
}

/// `path` with the folders that installers put programs in added at its end, those that exist
/// and are not on it yet: `~/.local/bin` (Claude Code's native installer), then on macOS
/// Homebrew's `/opt/homebrew/bin` and `/usr/local/bin`. An app opened from the Finder or a
/// desktop menu gets the system's short PATH, not the one the login shell sets up, so a
/// `claude` a terminal finds would otherwise be missing. `None` when nothing is added.
#[cfg(not(windows))]
pub fn with_install_dirs(path: Option<&std::ffi::OsStr>, home: Option<&Path>) -> Option<OsString> {
    let mut dirs: Vec<PathBuf> = path.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    let before = dirs.len();
    let usual = home.map(|h| h.join(".local/bin")).into_iter().chain(
        cfg!(target_os = "macos")
            .then(|| [PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")])
            .into_iter()
            .flatten(),
    );
    for dir in usual {
        if dir.is_absolute() && dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    (dirs.len() > before).then(|| std::env::join_paths(dirs).ok()).flatten()
}

/// A regular file (through links) that may be started: on Unix, one with an execute bit.
pub(crate) fn executable(path: &Path) -> bool {
    #[cfg(windows)]
    return path.is_file();
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
}

/// Why a program cannot be started: for Claude Code with the way to install it, otherwise generic.
fn not_native_text(program: &Path) -> &'static str {
    let claude = program.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("claude"));
    if cfg!(windows) {
        if claude {
            "Claude Code was not found. Switch needs the native claude.exe; npm and batch copies do not count.          Install it in PowerShell with: irm https://claude.ai/install.ps1 | iex"
        } else {
            "A native .exe is required; batch shims are not supported"
        }
    } else if claude {
        "Claude Code was not found. Install it with: curl -fsSL https://claude.ai/install.sh | bash"
    } else {
        "The program was not found, or it is not executable"
    }
}

#[cfg(test)]
mod not_native_tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn the_native_installers_folder_joins_a_short_path_at_its_end_once() {
        let home = crate::testing::Scratch::created("cs-install-dirs");
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let short = std::ffi::OsString::from("/usr/bin:/bin");
        let longer = with_install_dirs(Some(&short), Some(&home)).unwrap();
        let dirs: Vec<PathBuf> = std::env::split_paths(&longer).collect();
        assert_eq!(&dirs[..2], [PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        assert_eq!(dirs[2], bin);
        assert_eq!(with_install_dirs(Some(&longer), Some(&home)), None, "nothing new to add");
        // A home without the folder adds nothing for it.
        let bare = crate::testing::Scratch::created("cs-install-dirs-bare");
        assert!(
            with_install_dirs(Some(&short), Some(&bare))
                .is_none_or(|p| !std::env::split_paths(&p).any(|d| d.starts_with(&*bare)))
        );
    }

    #[test]
    fn only_claude_gets_the_install_text() {
        assert!(not_native_text(Path::new("claude")).contains("Claude Code was not found"));
        if cfg!(windows) {
            assert!(not_native_text(Path::new(r"C:\bin\claude.cmd")).contains("irm https://claude.ai"));
            assert_eq!(
                not_native_text(Path::new("pwsh.cmd")),
                "A native .exe is required; batch shims are not supported"
            );
        } else {
            assert!(not_native_text(Path::new("/opt/bin/claude")).contains("claude.ai/install.sh"));
            assert!(!not_native_text(Path::new("pwsh")).contains("claude.ai"));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn on_unix_an_executable_file_counts_and_a_plain_one_does_not() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::testing::Scratch::created("cs-native-unix");
        let script = dir.join("tool");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let path = OsString::from(dir.as_os_str());
        assert!(native_on_path(&script, &path).is_err(), "not executable");
        assert!(native_on_path(Path::new("tool"), &path).is_err());
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(native_on_path(&script, &path).unwrap(), script);
        assert_eq!(native_on_path(Path::new("tool"), &path).unwrap(), script);
        assert!(native_on_path(Path::new("sub/tool"), &path).is_err(), "a relative path with a folder");
        assert!(native_on_path(&dir, &path).is_err(), "a folder");
    }
}

/// Configure a command whose executable has already been resolved by the caller.
pub fn command_for(launch: &Launch, program: &Path) -> Command {
    command_for_exec(launch, program, program)
}

fn command_for_exec(launch: &Launch, exec: &Path, program: &Path) -> Command {
    let mut cmd = Command::new(exec);
    #[cfg(unix)]
    if exec != program {
        std::os::unix::process::CommandExt::arg0(&mut cmd, program);
    }
    cmd.args(&launch.args);
    if let Some(dir) = &launch.cwd {
        cmd.current_dir(dir);
    }
    window_flags(&mut cmd, launch.place);
    for name in claude_switch_core::launch::child_removals(launch) {
        cmd.env_remove(name);
    }
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }
    if crate::cc_update::own::is_own(program) {
        let (name, value) = crate::cc_update::own::NO_SELF_UPDATE;
        cmd.env(name, value);
    }
    cmd
}

/// The verb and target `open_folder` hands the shell: "explore" and the folder with a trailing
/// separator, so the shell opens the folder itself and never resolves `C:\proj\build` to a
/// sibling `build.exe`, `.bat` or `.cmd` (review of `s-chat`, 2026-12-04).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn folder_shell_call(folder: &Path) -> (&'static str, OsString) {
    let mut target = folder.as_os_str().to_owned();
    if !target.to_string_lossy().ends_with(['\\', '/']) {
        target.push("\\");
    }
    ("explore", target)
}

/// Opens `folder` in Explorer through the shell, as a double-click would. Only an existing folder
/// with an absolute path: never a file, so nothing can be started this way. Elsewhere it is the
/// desktop's file manager, through the program that opens things with it.
pub fn open_folder(folder: &Path) -> io::Result<()> {
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    #[cfg(windows)]
    {
        // Queued: the shell can wait on Explorer for ever, so never on the window thread. A
        // failure of the shell itself comes back through `shell_open::Queue::take_failures`.
        let (verb, target) = folder_shell_call(folder);
        crate::shell_open::open("Could not open the folder", verb, target, Default::default()).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        // Queued the same way, so a slow desktop never holds the window thread.
        let (program, target) = folder_opener(folder);
        let owned = folder.to_path_buf();
        // Through the one place that, under test, records the call instead of making it.
        crate::shell_open::global()
            .submit_task("Could not open the folder", target.clone(), Default::default(), move || {
                crate::shell_open::made(
                    || std::process::Command::new(program).arg(&owned).spawn().map(drop),
                    "open",
                    &target,
                )
            })
            .map(|_| ())
    }
}

/// The program that opens a folder with the desktop's file manager (the one the toolkit's own
/// opener starts), and what it is given: the folder as it is, since a folder opens as a folder.
#[cfg(not(windows))]
fn folder_opener(folder: &Path) -> (&'static str, OsString) {
    (if cfg!(target_os = "macos") { "open" } else { "xdg-open" }, folder.as_os_str().to_owned())
}

/// Whether [`reveal`] can show a file in its folder here (Explorer: Windows only).
pub const REVEALS: bool = cfg!(windows);

/// Explorer's `/select,` with `path` quoted as one argument: Explorer splits its command line at
/// commas, so an unquoted `C:\out\a,b.zip` selected nothing. A path with a quote is refused (links
/// never hold one).
#[cfg_attr(not(windows), allow(dead_code))]
fn select_arg(path: &Path) -> io::Result<OsString> {
    if path.as_os_str().to_string_lossy().contains('"') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut arg = OsString::from("/select,\"");
    arg.push(path.as_os_str());
    arg.push("\"");
    Ok(arg)
}

pub fn reveal(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut folder = [0u16; 260];
        // SAFETY: the supplied buffer matches the capacity passed to GetWindowsDirectoryW.
        let n = unsafe {
            windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(
                folder.as_mut_ptr(),
                folder.len() as u32,
            )
        } as usize;
        if n == 0 || n >= folder.len() {
            return Err(io::Error::last_os_error());
        }
        use std::os::windows::ffi::OsStringExt as _;
        let program = PathBuf::from(OsString::from_wide(&folder[..n])).join("explorer.exe");
        let launch = Launch {
            program,
            args: vec![],
            cwd: None,
            env: Default::default(),
            env_remove: Vec::new(),
            place: Place::Detached,
            label: String::new(),
        };
        // One raw argument, quoted here: `Command` quotes only an argument with a space. Through
        // the one place that, under test, records the call instead of making it.
        let selected = select_arg(path)?;
        let target = path.as_os_str().to_owned();
        crate::shell_open::made(
            || command_for(&launch, &native_program(&launch.program)?).raw_arg(selected).spawn().map(drop),
            "select",
            &target,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
fn window_flags(c: &mut Command, place: Place) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    c.creation_flags(if place == Place::Terminal { CREATE_NEW_CONSOLE } else { CREATE_NO_WINDOW });
}

#[cfg(not(windows))]
fn window_flags(_c: &mut Command, _place: Place) {}

/// A bare program name found on `path`, trying each of `pathext` when it has no extension (so an
/// npm-installed `claude.cmd` is found as well as `claude.exe`). A name with a folder in it, or
/// one not found, is `None`: the caller passes it on as it is. Windows only: elsewhere a program
/// has no extension to try.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn resolve(program: &Path, path: &OsString, pathext: &OsString) -> Option<PathBuf> {
    if program.components().count() != 1 || program.as_os_str().is_empty() {
        return None;
    }
    let exts: Vec<String> =
        pathext.to_string_lossy().split(';').filter(|e| !e.is_empty()).map(str::to_string).collect();
    let has_ext = program.extension().is_some();
    for dir in std::env::split_paths(path) {
        if !dir.is_absolute() {
            continue;
        }
        if has_ext {
            let p = dir.join(program);
            if p.is_file() {
                return Some(p);
            }
            continue;
        }
        for ext in &exts {
            let mut name = program.as_os_str().to_os_string();
            name.push(ext.to_lowercase());
            let p = dir.join(&name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn explorer_gets_the_path_to_select_quoted_whole_even_with_a_comma() {
        let arg = select_arg(Path::new(r"C:\out\a,b.zip")).unwrap();
        assert_eq!(arg, r#"/select,"C:\out\a,b.zip""#);
        assert!(select_arg(Path::new(r#"C:\out\a".zip"#)).is_err());
    }

    #[test]
    fn a_folder_opens_as_a_folder_never_as_a_sibling_program() {
        // `C:\proj\build` beside `build.cmd`: "open" on the bare name could run the script.
        let dir = crate::testing::Scratch::created("cs-open-folder");
        let folder = dir.join("build");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(dir.join("build.cmd"), "@echo should never run").unwrap();
        let (verb, target) = folder_shell_call(&folder);
        assert_eq!(verb, "explore");
        assert_eq!(target, OsString::from(format!("{}\\", folder.display())));
        let (_, kept) = folder_shell_call(&PathBuf::from(target.clone()));
        assert_eq!(kept, target, "a trailing separator is not doubled");
        assert!(open_folder(&dir.join("build.cmd")).is_err(), "a file is refused");
    }

    /// Linux and macOS: a folder is opened with the desktop's file manager, not refused as
    /// unsupported, which left Settings' Open for Switch's skills folder failing every time.
    #[cfg(not(windows))]
    #[test]
    fn a_folder_opens_with_the_desktops_file_manager() {
        let dir = crate::testing::Scratch::created("cs-open-folder-unix");
        let folder = dir.join("build");
        std::fs::create_dir(&folder).unwrap();
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        assert_eq!(folder_opener(&folder), (program, OsString::from(folder.as_os_str())));
        assert!(open_folder(&folder).is_ok(), "queued for the desktop");
        // Under test the desktop's file manager is not started: the call is recorded. (Started
        // for real, its failure on a machine without it was shown by another test's window.)
        let asked = folder.as_os_str().to_owned();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !crate::shell_open::asked().iter().any(|(verb, target)| *verb == "open" && *target == asked) {
            assert!(std::time::Instant::now() < until, "not recorded: {:?}", crate::shell_open::asked());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::write(dir.join("build.txt"), "x").unwrap();
        assert!(open_folder(&dir.join("build.txt")).is_err(), "a file is refused");
        assert!(open_folder(&dir.join("missing")).is_err(), "a missing folder is refused");
    }

    fn launch(place: Place) -> Launch {
        let mut env = BTreeMap::new();
        env.insert("CLAUDE_CONFIG_DIR".to_string(), r"C:\x\cli".to_string());
        Launch {
            program: "claude".into(),
            args: vec!["--resume".into(), "abc def".into()],
            cwd: Some(PathBuf::from(r"C:\work\my project")),
            env,
            env_remove: vec!["ANTHROPIC_API_KEY".into()],
            place,
            label: "main · test".into(),
        }
    }

    fn args(c: &Command) -> Vec<String> {
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    fn envs(c: &Command) -> Vec<(String, Option<String>)> {
        c.get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect()
    }

    fn scratch(name: &str) -> crate::testing::Scratch {
        crate::testing::Scratch::created(&format!("claude-switch-run-{name}"))
    }

    #[test]
    fn only_a_detached_hand_over_to_the_desktop_app_needs_a_terminal() {
        let mut l = launch(Place::Detached);
        assert!(!needs_terminal(&l));
        l.args.insert(0, "--desktop".into());
        assert!(needs_terminal(&l));
        l.place = Place::Terminal;
        assert!(!needs_terminal(&l));
    }

    #[cfg(windows)]
    #[test]
    fn desktop_requests_use_the_worker_and_unverified_explicit_executables_are_refused() {
        let mut launch = launch(Place::Detached);
        launch.program = "Claude.exe".into();
        assert!(needs_desktop_worker(&launch));
        assert!(!needs_terminal(&launch));
        let tmp = scratch("unverified-desktop");
        for name in ["Claude.exe", "claude-desktop.exe"] {
            launch.program = tmp.join(name);
            assert_eq!(
                run(&launch).unwrap_err().to_string(),
                "Claude Desktop requires a verified installation request."
            );
        }
        std::fs::remove_dir(tmp).unwrap();
    }

    #[test]
    fn what_a_terminal_printed_becomes_one_plain_line() {
        let raw = b"]0;claude[31mNo session found[0m
  with ID 1.[?25h
";
        assert_eq!(plain_text(raw), "No session found with ID 1.");
        assert_eq!(plain_text(b"[2J"), "");
    }

    #[cfg(windows)]
    #[test]
    fn an_unseen_run_reports_what_a_failing_program_said_and_nothing_for_a_good_one() {
        let mut l = launch(Place::Detached);
        l.cwd = None;
        l.program = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        // A clock that stays at the start: only the program's end ends the wait, never the
        // 30-second limit, which a loaded machine could reach (2026-12-17). Only a lost exit, still
        // unseen after two real minutes, reaches the limit, so it fails with the error printed
        // instead of hanging.
        let run = |l: &Launch| {
            let begun = Instant::now();
            let clock = || if begun.elapsed() < Duration::from_secs(120) { Duration::ZERO } else { Duration::MAX };
            run_unseen_timed(l, native_program, || false, || Ok(()), clock)
        };
        l.args = vec!["/d".into(), "/c".into(), "echo no such session& exit 3".into()];
        assert_eq!(run(&l).unwrap_err().to_string(), "no such session");
        l.args = vec!["/d".into(), "/c".into(), "echo fine".into()];
        let good = run(&l);
        assert!(good.is_ok(), "{good:?}");
    }

    #[test]
    fn desktop_handoff_polls_until_its_thirty_second_deadline_then_returns_timeout() {
        let now = std::cell::Cell::new(29_950);
        let mut polled = false;
        let error = wait_for_handoff(
            || Duration::from_millis(now.get()),
            || false,
            || {
                assert!(!polled, "polled at or beyond the deadline");
                polled = true;
                None
            },
            || now.set(30_000),
        )
        .unwrap_err();
        assert!(polled);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn desktop_handoff_wait_preserves_a_cli_failure_after_the_old_four_second_cutoff() {
        let now = std::cell::Cell::new(0);
        let error = wait_for_handoff(
            || Duration::from_millis(now.get()),
            || false,
            || (now.get() == 4_200).then(|| Err(io::Error::other("handoff failed"))),
            || {
                assert_eq!(now.replace(4_200), 0, "did not return the ready failure");
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "handoff failed");
    }

    /// A real hand-over: `CS_DESKTOP_SESSION` is the session's id and `CS_DESKTOP_CWD` its folder.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens a session in the desktop app"]
    fn a_real_session_is_handed_to_the_desktop_app() {
        let id = std::env::var("CS_DESKTOP_SESSION").unwrap();
        let l = Launch {
            program: "claude".into(),
            args: vec!["--desktop".into(), "--resume".into(), id],
            cwd: Some(PathBuf::from(std::env::var("CS_DESKTOP_CWD").unwrap())),
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            place: Place::Detached,
            label: String::new(),
        };
        let started = Instant::now();
        let result = run_unseen(&l, native_program, || false, || Ok(()));
        println!("{result:?} after {:?}", started.elapsed());
        assert!(result.is_ok());
    }

    /// An empty stand-in for Claude Code in `dir` that counts as a program: `claude.exe` on
    /// Windows, an executable `claude` elsewhere.
    fn fake_claude(dir: &Path) -> PathBuf {
        let path = dir.join(if cfg!(windows) { "claude.exe" } else { "claude" });
        std::fs::write(&path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    #[test]
    fn a_detached_launch_runs_the_program_itself_in_its_folder_with_its_environment() {
        let d = scratch("detached");
        let path = fake_claude(&d);
        let c = command(&launch(Place::Detached), &d.to_path_buf().into_os_string(), &".EXE".into()).unwrap();
        assert_eq!(c.get_program(), path.as_os_str());
        assert_eq!(args(&c), ["--resume", "abc def"]);
        assert_eq!(c.get_current_dir(), Some(Path::new(r"C:\work\my project")));
        let e = envs(&c);
        assert!(e.contains(&("CLAUDE_CONFIG_DIR".into(), Some(r"C:\x\cli".into()))));
        assert!(e.contains(&("ANTHROPIC_API_KEY".into(), None)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_terminal_launch_uses_the_executable_and_never_interprets_the_folder_as_a_command() {
        let d = scratch("terminal");
        let program = fake_claude(&d);
        let mut l = launch(Place::Terminal);
        l.cwd = Some(d.join("R&D"));
        let c = command(&l, &d.to_path_buf().into_os_string(), &".EXE".into()).unwrap();
        assert_eq!(c.get_program(), program.as_os_str());
        assert_eq!(args(&c), ["--resume", "abc def"]);
        assert_eq!(c.get_current_dir(), l.cwd.as_deref());
        assert!(envs(&c).contains(&("CLAUDE_CONFIG_DIR".into(), Some(r"C:\x\cli".into()))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn batch_only_is_refused_even_with_safe_arguments_and_windows_terminal_present() {
        let d = scratch("wt");
        std::fs::write(d.join("wt.exe"), b"").unwrap();
        std::fs::write(d.join("claude.cmd"), b"").unwrap();
        let mut l = launch(Place::Terminal);
        let path = d.to_path_buf().into_os_string();
        assert!(command(&l, &path, &".EXE;.CMD".into()).is_err());
        l.args = vec!["auth".into(), "login".into()];
        assert!(command(&l, &path, &".EXE;.CMD".into()).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_launch_with_no_folder_names_none() {
        let d = scratch("no-folder");
        fake_claude(&d);
        let mut l = launch(Place::Terminal);
        l.cwd = None;
        let c = command(&l, &d.to_path_buf().into_os_string(), &".EXE".into()).unwrap();
        assert_eq!(args(&c), ["--resume", "abc def"]);
        assert_eq!(c.get_current_dir(), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn resolve_finds_a_bare_name_by_its_extensions_and_leaves_paths_and_unknown_names_alone() {
        let d = scratch("resolve");
        std::fs::write(d.join("tool.cmd"), b"").unwrap();
        let path = d.to_path_buf().into_os_string();
        assert_eq!(resolve(Path::new("tool"), &path, &".EXE;.CMD".into()), Some(d.join("tool.cmd")));
        assert_eq!(resolve(Path::new("tool.cmd"), &path, &".EXE".into()), Some(d.join("tool.cmd")));
        assert_eq!(resolve(Path::new("missing"), &path, &".EXE;.CMD".into()), None);
        assert_eq!(resolve(&d.join("tool.cmd"), &path, &".CMD".into()), None);
        assert_eq!(resolve(Path::new(""), &path, &".CMD".into()), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
