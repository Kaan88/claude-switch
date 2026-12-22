//! The sandbox Bash runs in when a tab is in auto mode (roadmap M6, decision E11): the tab's folder
//! and the temporary folders are writable, everything else is read-only, and the network is off
//! unless the tab allows it. The Windows policy also protects project metadata; in a tab's
//! Sandbox mode Linux and macOS keep what Git takes commands from read-only ([`git`]).
//!
//! - **Linux:** Landlock for files (ABI 3, kernel 6.2 or later, so truncating is covered too) and
//!   a seccomp filter that allows only Unix sockets, both set in the child before it runs the shell.
//!   Where Landlock has scoping (ABI 6, kernel 6.12), abstract Unix sockets and signals to
//!   processes outside the sandbox are refused too. Nothing to install. Landlock cannot protect
//!   `.git` inside a writable folder: read-only mounts in a namespace of the command's own do;
//!   where the system allows none, the folders above `.git` take no new entries.
//! - **macOS:** `/usr/bin/sandbox-exec` with a profile written here.
//! - **Windows:** Microsoft MXC ProcessContainer only. Off pending owner approval.
//!
//! Known limits: a Unix socket file stays reachable, so a program that talks to a local daemon
//! through one (Docker's, systemd's user bus) is not stopped by the sandbox itself; the commands
//! that do that ask even in auto mode ([`crate::rules`]). Changing a file's mode or owner outside
//! the folder is not limited on Linux.

use std::path::{Path, PathBuf};
use std::process::Command;

pub mod caches;
pub(crate) mod git;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod keep;

/// What a sandboxed command may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Folders the command may write in, with what is under them.
    pub writable: Vec<PathBuf>,
    /// IP sockets are allowed.
    pub network: bool,
    /// On Linux and macOS: `.git`, hooks and included Git config inside the writable folders stay
    /// read-only ([`git`]). On Windows they always do.
    pub protect_git: bool,
}

/// Platform whose sandbox policy is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SandboxPlatform {
    Windows,
    Linux,
    MacOs,
    Other,
}

impl SandboxPlatform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Linux => "Linux",
            Self::MacOs => "macOS",
            Self::Other => "system",
        }
    }
}

/// Uncertain diagnostic category inferred from a sandboxed command's nonzero output.
/// Text printed by a command never proves sandbox provenance or recommends widening permissions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SandboxHint {
    ProtectedMetadata,
    NetworkOff,
    FilesystemAccess { folder: Option<String> },
}

/// Structured sandbox refusal or careful diagnostic hint shared across foreground,
/// background, timeout hand-over, preparation errors, and trusted launcher failures.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SandboxRefusal {
    /// Trusted: sandbox setup or policy validation refused to start the command.
    Preparation { reason: String },
    /// Trusted: sandbox launcher reported a failure over its parent-owned status channel.
    Launcher { reason: String },
    /// Uncertain: command ran in the sandbox and exited nonzero with matching diagnostic text.
    PossibleHint { category: SandboxHint },
}

/// The way on that keeps the command in the sandbox.
const ALLOW_FOLDER: &str = " Write inside the working folder instead if the tool can. If this is a trusted build cache \
     folder, the user can allow it under Settings › Native agent › Folders that commands may also write to in auto \
     mode, and the command then runs in the sandbox.";

impl SandboxRefusal {
    /// Formats this structured outcome using the exact policy text of `platform`.
    /// Untrusted command output (`PossibleHint`) never recommends widening permissions.
    pub fn render(&self, platform: SandboxPlatform, network: bool, unattended: bool, repeated: bool) -> String {
        let sys = platform.label();
        if let (Self::PossibleHint { category: SandboxHint::FilesystemAccess { folder: Some(folder) } }, false) =
            (self, unattended)
            && folder.split(['/', '\\']).any(|part| part.eq_ignore_ascii_case(".git"))
        {
            return format!(
                "Note: this command ran in the {sys} sandbox, where .git is read-only. The output mentions a \
                 permission error for \"{folder}\", which may come from the sandbox or from the command itself. \
                 .git cannot be allowed there: run the rest of the command in the sandbox and leave its Git part for \
                 a command of its own."
            );
        }
        match self {
            Self::Preparation { reason } => {
                let tail = if unattended {
                    " This session is unattended and cannot ask to run outside the sandbox; do not retry this command."
                } else if repeated {
                    " This refusal was already reported for this command; do not retry it."
                } else {
                    " Do not retry it unchanged."
                };
                format!("The {sys} sandbox refused to prepare this command: {reason}.{tail}").replace("..", ".")
            }
            Self::Launcher { reason } => {
                let tail = if unattended {
                    " This session is unattended and cannot ask to run outside the sandbox; do not retry this command."
                } else if repeated {
                    " This refusal was already reported for this command; do not retry it."
                } else {
                    " Do not retry it unchanged."
                };
                format!("The {sys} sandbox launcher could not run this command: {reason}.{tail}").replace("..", ".")
            }
            Self::PossibleHint { category } => {
                let body = match (platform, category) {
                    (SandboxPlatform::Windows, SandboxHint::ProtectedMetadata) => {
                        "Note: this command ran in the Windows sandbox, where project metadata and config files \
                         (such as .git, .claude, .mcp.json, .vscode, .cargo) are read-only. The output mentions an \
                         access error near such a path, which may come from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::Windows, SandboxHint::NetworkOff) if !network => {
                        "Note: this command ran in the Windows sandbox with network access off. The output mentions \
                         a network error, which may come from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::Windows, SandboxHint::FilesystemAccess { folder: Some(folder) }) => {
                        return format!(
                            "Note: this command ran in the Windows sandbox, where only the working folder, its \
                             container temporary folder, and any extra folders allowed in Settings are writable. \
                             The output mentions an access error for \"{folder}\", which may come from the sandbox \
                             or from the command itself.{}",
                            if unattended {
                                " This session is unattended and cannot approve running outside the sandbox."
                            } else if repeated {
                                " Do not retry this command in a loop."
                            } else {
                                ALLOW_FOLDER
                            }
                        );
                    }
                    (SandboxPlatform::Windows, _) => {
                        "Note: this command ran in the Windows sandbox, where only the working folder, its \
                         container temporary folder, and any extra folders allowed in Settings are writable, and \
                         listed private locations are blocked. The output mentions an access error, which may come \
                         from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::Linux, SandboxHint::NetworkOff) if !network => {
                        "Note: this command ran in the Linux sandbox with IP network access off. The output mentions \
                         a network error, which may come from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::Linux, SandboxHint::FilesystemAccess { folder: Some(folder) }) => {
                        return format!(
                            "Note: this command ran in the Linux sandbox, where only the working folder, temporary \
                             folders, and any extra folders allowed in Settings are writable. The output mentions a \
                             permission error for \"{folder}\", which may come from the sandbox or from the command \
                             itself.{}",
                            if unattended {
                                " This session is unattended and cannot approve running outside the sandbox."
                            } else if repeated {
                                " Do not retry this command in a loop."
                            } else {
                                ALLOW_FOLDER
                            }
                        );
                    }
                    (SandboxPlatform::Linux, _) => {
                        "Note: this command ran in the Linux sandbox, where only the working folder and temporary \
                         folders are writable. The output mentions a permission error, which may come from the \
                         sandbox or from the command itself."
                    }
                    (SandboxPlatform::MacOs, SandboxHint::NetworkOff) if !network => {
                        "Note: this command ran in the macOS sandbox with IP network access off. The output mentions \
                         a network error, which may come from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::MacOs, SandboxHint::FilesystemAccess { folder: Some(folder) }) => {
                        return format!(
                            "Note: this command ran in the macOS sandbox, where only the working folder, temporary \
                             folders, and any extra folders allowed in Settings are writable. The output mentions a \
                             permission error for \"{folder}\", which may come from the sandbox or from the command \
                             itself.{}",
                            if unattended {
                                " This session is unattended and cannot approve running outside the sandbox."
                            } else if repeated {
                                " Do not retry this command in a loop."
                            } else {
                                ALLOW_FOLDER
                            }
                        );
                    }
                    (SandboxPlatform::MacOs, _) => {
                        "Note: this command ran in the macOS sandbox, where only the working folder and temporary \
                         folders are writable. The output mentions a permission error, which may come from the \
                         sandbox or from the command itself."
                    }
                    (SandboxPlatform::Other, SandboxHint::NetworkOff) if !network => {
                        "Note: this command ran in the sandbox with network access off. The output mentions a \
                         network error, which may come from the sandbox or from the command itself."
                    }
                    (SandboxPlatform::Other, _) => {
                        "Note: this command ran in the sandbox. The output mentions a permission error, which may \
                         come from the sandbox or from the command itself."
                    }
                };
                if unattended {
                    format!("{body} This session is unattended and cannot approve running outside the sandbox.")
                } else if repeated {
                    format!("{body} Do not retry this command in a loop.")
                } else {
                    body.to_owned()
                }
            }
        }
    }
}

/// A sandboxed command ready to spawn, together with any trusted launcher sideband channel.
pub struct PreparedCommand {
    pub command: Command,
    pub launcher_status: Option<PathBuf>,
    /// Parent-allocated container ledger record path on Windows, settled only after the job
    /// is confirmed ended and the container is confirmed gone.
    pub container_record: Option<PathBuf>,
}

/// Settles a Windows container tracking record after the outer job is confirmed ended.
/// Removes the record only when the container is confirmed gone; otherwise leaves it for recovery.
pub(crate) fn settle_container_record(path: &Path) {
    #[cfg(windows)]
    windows::settle_container_record(path);
    #[cfg(not(windows))]
    let _ = path;
}

impl Sandbox {
    /// The tab's folder and the temporary folders writable.
    pub fn for_folder(cwd: &Path, network: bool) -> Sandbox {
        Self::for_folder_with_extra(cwd, network, &[])
    }

    /// The tab's folder, any validated user-chosen extra writable folders, and (on Unix/macOS)
    /// the temporary folders writable. `writable[0]` is always the tab's project folder.
    pub fn for_folder_with_extra(cwd: &Path, network: bool, extra_writable: &[PathBuf]) -> Sandbox {
        let mut writable = vec![cwd.to_path_buf()];
        writable.extend(extra_writable.iter().cloned());
        // Windows PSEC provides a single per-container AC\Temp directory automatically.
        // Never grant write access to the user's host temp folder.
        if !cfg!(windows) {
            writable.push(std::env::temp_dir());
        }
        if cfg!(unix) {
            writable.push(PathBuf::from("/tmp"));
            writable.push(PathBuf::from("/var/tmp"));
        }
        let mut seen = Vec::new();
        for p in writable {
            // Landlock and Seatbelt match the real path: `/tmp` is `/private/tmp` on macOS.
            let real = std::fs::canonicalize(&p).unwrap_or(p);
            if real.is_dir() && !seen.contains(&real) {
                seen.push(real);
            }
        }
        Sandbox { writable: seen, network, protect_git: false }
    }

    /// The same with [`Self::protect_git`] set.
    pub fn protecting_git(mut self, on: bool) -> Sandbox {
        self.protect_git = on;
        self
    }
}

/// Validates a user-chosen folder for "Folders that commands may also write to in auto mode" (C1).
/// Never allows a drive/filesystem root, a private folder, or a parent of a private folder.
pub fn validate_extra_writable_folder(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Choose an existing folder.".into());
    }
    caches::refuse_cargo_home(path)?;
    #[cfg(windows)]
    {
        windows::validate_extra_writable(path)
    }
    #[cfg(not(windows))]
    {
        let real = std::fs::canonicalize(path).map_err(|_| "Cannot resolve that folder.".to_owned())?;
        if real.parent().is_none() {
            return Err("A drive or filesystem root cannot be added.".into());
        }
        if real.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git")) {
            return Err("A repository's .git folder cannot be added: Git runs what is in it.".into());
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).and_then(|h| std::fs::canonicalize(h).ok()) {
            if home.starts_with(&real) {
                return Err(
                    "Your home folder or a parent of it cannot be added because it contains private files.".into()
                );
            }
            for rel in
                [".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".claude", ".codex", ".config/claude-switch"]
            {
                let priv_path = home.join(rel);
                if real.starts_with(&priv_path) || priv_path.starts_with(&real) {
                    return Err("A private folder or a parent of one cannot be added.".into());
                }
            }
        }
        Ok(real)
    }
}

/// Non-blocking view of whether the sandbox is ready, not yet checked, or unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// Verified and ready to run sandboxed commands.
    Ready,
    /// Supported on this platform, but the runtime probe/launch check has not run yet
    /// (Windows defers it until the user first enables auto mode).
    Unchecked,
    /// Unavailable on this system, with a plain-English reason for the UI.
    Unavailable(String),
}

static AVAILABLE: std::sync::RwLock<Option<Result<(), String>>> = std::sync::RwLock::new(None);

/// True when an availability error represents a transient or environment block (slow startup
/// timeout, restricted Windows PowerShell, or unloaded user profile) that the user may retry
/// without restarting Switch. Permanent unsupported-OS or real sandbox policy failures return
/// `false` and stay final.
pub fn is_retryable_availability_error(reason: &str) -> bool {
    reason.contains("click Retry")
        || reason.contains("slow start")
        || reason.contains("Windows PowerShell is restricted")
        || reason.contains("Sign in to Windows to load your user profile")
}

/// Clears a cached retryable availability failure so the next check re-runs on a worker.
/// Never clears a ready state or a permanent policy/unsupported failure.
pub fn clear_retryable_availability() -> bool {
    let mut guard = AVAILABLE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(Err(why)) = guard.as_ref()
        && is_retryable_availability_error(why)
    {
        *guard = None;
        return true;
    }
    false
}

#[cfg(any(test, feature = "fake"))]
pub mod testing {
    use std::process::Command;
    use std::sync::{Arc, Mutex, RwLock};

    use super::{Availability, PreparedCommand, Sandbox, SandboxRefusal};

    type LauncherFn = Arc<dyn Fn(&Sandbox, Command) -> Result<PreparedCommand, SandboxRefusal> + Send + Sync>;

    #[derive(Clone)]
    pub(super) struct Override {
        pub(super) availability: Availability,
        pub(super) launcher: Option<LauncherFn>,
    }

    static OVERRIDE: RwLock<Option<Override>> = RwLock::new(None);
    static SERIAL: Mutex<()> = Mutex::new(());

    pub(super) fn current() -> Option<Override> {
        OVERRIDE.read().unwrap().clone()
    }

    /// RAII guard that injects sandbox availability and optional launcher behavior for ordinary
    /// tests, so flipping release gates never starts real Windows MXC containers during tests.
    pub struct SandboxOverride {
        _serial: std::sync::MutexGuard<'static, ()>,
        previous: Option<Override>,
    }

    impl SandboxOverride {
        /// Serializes a test that asserts real un-overridden availability against other tests that
        /// install a `SandboxOverride`.
        pub fn none() -> Self {
            let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            let previous = OVERRIDE.write().unwrap().take();
            Self { _serial: serial, previous }
        }

        pub fn availability(availability: Availability) -> Self {
            Self::with_launcher(availability, None)
        }

        pub fn unavailable(reason: impl Into<String>) -> Self {
            Self::availability(Availability::Unavailable(reason.into()))
        }

        pub fn ready_with_launcher<F>(launcher: F) -> Self
        where
            F: Fn(&Sandbox, Command) -> Result<PreparedCommand, SandboxRefusal> + Send + Sync + 'static,
        {
            Self::with_launcher(Availability::Ready, Some(Arc::new(launcher)))
        }

        fn with_launcher(availability: Availability, launcher: Option<LauncherFn>) -> Self {
            let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            let previous = OVERRIDE.write().unwrap().replace(Override { availability, launcher });
            Self { _serial: serial, previous }
        }
    }

    impl Drop for SandboxOverride {
        fn drop(&mut self) {
            *OVERRIDE.write().unwrap() = self.previous.take();
        }
    }
}

/// Whether commands can be sandboxed on this system; the reason when they cannot. Checked once
/// (unless a retryable startup error is explicitly cleared via [`clear_retryable_availability`]).
pub fn available() -> Result<(), String> {
    #[cfg(any(test, feature = "fake"))]
    if let Some(ov) = testing::current() {
        return match ov.availability {
            Availability::Ready => Ok(()),
            Availability::Unavailable(why) => Err(why),
            Availability::Unchecked => Err("Sandbox availability has not been checked in this test.".into()),
        };
    }
    if let Some(cached) = AVAILABLE.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return cached;
    }
    let result = imp::available();
    let mut guard = AVAILABLE.write().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert(result).clone()
}

/// Non-blocking availability state for UI surfaces (tab menu and Settings).
/// On Windows this never runs the MXC probe or launch check; it returns [`Availability::Unchecked`]
/// until [`available`] has been called on a worker thread.
pub fn cached_availability() -> Availability {
    #[cfg(any(test, feature = "fake"))]
    if let Some(ov) = testing::current() {
        return ov.availability;
    }
    #[cfg(windows)]
    {
        if !windows::approved() {
            return Availability::Unavailable(windows::UNAPPROVED_REASON.into());
        }
        match AVAILABLE.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(Ok(())) => Availability::Ready,
            Some(Err(why)) => Availability::Unavailable(why.clone()),
            None => Availability::Unchecked,
        }
    }
    #[cfg(not(windows))]
    {
        match available() {
            Ok(()) => Availability::Ready,
            Err(why) => Availability::Unavailable(why),
        }
    }
}

/// Validates whether `cwd` is eligible for auto mode without launching any container
/// (F24 folder preflight check when the user switches auto mode on for a tab).
pub fn check_folder(cwd: &Path) -> Result<(), String> {
    if !cwd.is_dir() {
        return Err("The tab's working folder does not exist.".into());
    }
    #[cfg(windows)]
    {
        windows::check_folder(cwd)
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// Whether the Bash tool description should include the static sandbox note.
/// Constant for the lifetime of the process so prompt caching stays byte-for-byte stable
/// without triggering a Windows MXC check at startup.
pub fn note_included() -> bool {
    #[cfg(windows)]
    {
        windows::approved()
    }
    #[cfg(not(windows))]
    {
        available().is_ok()
    }
}

/// `cmd` made to run inside `sandbox`. Fails when the sandbox cannot be set up, so a command
/// never runs unsandboxed by mistake.
pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
    #[cfg(any(test, feature = "fake"))]
    if let Some(ov) = testing::current() {
        return match (ov.availability, ov.launcher) {
            (Availability::Ready, Some(launcher)) => launcher(sandbox, cmd).map(|p| p.command).map_err(|r| match r {
                SandboxRefusal::Preparation { reason } | SandboxRefusal::Launcher { reason } => reason,
                SandboxRefusal::PossibleHint { .. } => "Sandbox launcher refused.".into(),
            }),
            (Availability::Ready, None) => {
                Err("No test sandbox launcher injected; refusing to invoke host sandbox.".into())
            }
            (Availability::Unavailable(why), _) => Err(why),
            (Availability::Unchecked, _) => Err("Sandbox availability has not been checked in this test.".into()),
        };
    }
    available()?;
    imp::command(sandbox, cmd)
}

/// Like [`command`], returning a structured [`SandboxRefusal::Preparation`] on failure and
/// attaching any trusted launcher status channel (Windows).
pub fn prepare_command(sandbox: &Sandbox, cmd: Command) -> Result<PreparedCommand, SandboxRefusal> {
    #[cfg(any(test, feature = "fake"))]
    if let Some(ov) = testing::current() {
        return match (ov.availability, ov.launcher) {
            (Availability::Ready, Some(launcher)) => launcher(sandbox, cmd),
            (Availability::Ready, None) => Err(SandboxRefusal::Preparation {
                reason: "No test sandbox launcher injected; refusing to invoke host sandbox.".into(),
            }),
            (Availability::Unavailable(reason), _) => Err(SandboxRefusal::Preparation { reason }),
            (Availability::Unchecked, _) => Err(SandboxRefusal::Preparation {
                reason: "Sandbox availability has not been checked in this test.".into(),
            }),
        };
    }
    available().map_err(|reason| SandboxRefusal::Preparation { reason })?;
    #[cfg(windows)]
    {
        windows::prepare_command(sandbox, cmd).map_err(|reason| SandboxRefusal::Preparation { reason })
    }
    #[cfg(not(windows))]
    {
        imp::command(sandbox, cmd)
            .map(|command| PreparedCommand { command, launcher_status: None, container_record: None })
            .map_err(|reason| SandboxRefusal::Preparation { reason })
    }
}

/// For tests of the way without mounts, which the system they run on may not need.
#[cfg(all(target_os = "linux", feature = "fake"))]
pub use imp::{command_without_mounts, own_mounts};

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    use super::Sandbox;
    use super::keep::{Kept, Kind, kept, outermost};

    const SYS_CREATE_RULESET: libc::c_long = 444;
    const SYS_ADD_RULE: libc::c_long = 445;
    const SYS_RESTRICT_SELF: libc::c_long = 446;
    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;

    const WRITE_FILE: u64 = 1 << 1;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;

    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;
    /// The oldest Landlock this uses: ABI 3 handles truncating.
    const MIN_ABI: i64 = 3;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    fn abi() -> i64 {
        // SAFETY: the version query takes no attribute.
        unsafe { libc::syscall(SYS_CREATE_RULESET, std::ptr::null::<RulesetAttr>(), 0usize, CREATE_RULESET_VERSION) }
    }

    pub fn available() -> Result<(), String> {
        match abi() {
            n if n >= MIN_ABI => Ok(()),
            n if n >= 1 => Err("this Linux's Landlock is too old (kernel 6.2 or later is needed), so commands \
                                cannot be sandboxed."
                .into()),
            _ => Err("this Linux has no Landlock (kernel 6.2 or later, with Landlock on), so commands \
                      cannot be sandboxed."
                .into()),
        }
    }

    /// The write rights this kernel knows: the ones Landlock is told to handle.
    fn write_rights(abi: i64) -> u64 {
        let mut rights = WRITE_FILE
            | REMOVE_DIR
            | REMOVE_FILE
            | MAKE_CHAR
            | MAKE_DIR
            | MAKE_REG
            | MAKE_SOCK
            | MAKE_FIFO
            | MAKE_BLOCK
            | MAKE_SYM;
        if abi >= 2 {
            rights |= REFER;
        }
        if abi >= 3 {
            rights |= TRUNCATE;
        }
        rights
    }

    const SYS_MOUNT_SETATTR: libc::c_long = 442;
    const AT_RECURSIVE: libc::c_int = 0x8000;
    const MOUNT_ATTR_RDONLY: u64 = 1;

    #[repr(C)]
    struct MountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }

    /// Mounts that keep parts of the writable folders read-only: in a mount namespace of the
    /// command's own, made in the child. Landlock cannot take a right back below a folder it
    /// allows. Once Landlock holds, the command can change no mount.
    struct Mounts {
        uid_map: Vec<u8>,
        gid_map: Vec<u8>,
        /// Each path is mounted on itself, so it cannot be moved away; `true` makes it read-only.
        binds: Vec<(CString, bool)>,
        cwd: Option<CString>,
    }

    fn c_path(path: &std::path::Path) -> Result<CString, String> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| "A folder name has a NUL in it.".to_owned())
    }

    fn check(result: libc::c_long) -> std::io::Result<()> {
        if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    }

    fn write_proc(path: &std::ffi::CStr, text: &[u8]) -> std::io::Result<()> {
        // SAFETY: a valid C string and buffer; the descriptor is closed here.
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            check(fd.into())?;
            let wrote = libc::write(fd, text.as_ptr().cast(), text.len());
            let result = check(wrote as libc::c_long);
            libc::close(fd);
            result
        }
    }

    impl Mounts {
        fn new(binds: &[(&std::path::Path, bool)], cwd: Option<&std::path::Path>) -> Result<Mounts, String> {
            // SAFETY: no arguments, and they cannot fail.
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            Ok(Mounts {
                uid_map: format!("{uid} {uid} 1\n").into_bytes(),
                gid_map: format!("{gid} {gid} 1\n").into_bytes(),
                binds: binds.iter().map(|(p, ro)| Ok((c_path(p)?, *ro))).collect::<Result<_, String>>()?,
                cwd: cwd.map(c_path).transpose()?,
            })
        }

        /// Runs in the child between fork and exec: system calls on memory made before.
        fn enter(&self) -> std::io::Result<()> {
            // SAFETY: valid C strings and structures that live across each call.
            unsafe {
                check(libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS).into())?;
                write_proc(c"/proc/self/setgroups", b"deny")?;
                write_proc(c"/proc/self/uid_map", &self.uid_map)?;
                write_proc(c"/proc/self/gid_map", &self.gid_map)?;
                let none = std::ptr::null();
                check(libc::mount(none, c"/".as_ptr(), none, libc::MS_REC | libc::MS_SLAVE, none.cast()).into())?;
                for (path, readonly) in &self.binds {
                    let path = path.as_ptr();
                    check(libc::mount(path, path, none, libc::MS_BIND | libc::MS_REC, none.cast()).into())?;
                    if *readonly {
                        let attr = MountAttr { attr_set: MOUNT_ATTR_RDONLY, attr_clr: 0, propagation: 0, userns_fd: 0 };
                        let size = std::mem::size_of::<MountAttr>();
                        check(libc::syscall(
                            SYS_MOUNT_SETATTR,
                            libc::AT_FDCWD,
                            path,
                            AT_RECURSIVE,
                            &attr as *const MountAttr,
                            size,
                        ))?;
                    }
                }
                // The folder it is in is still the one below the new mounts.
                if let Some(cwd) = &self.cwd {
                    check(libc::chdir(cwd.as_ptr()).into())?;
                }
            }
            Ok(())
        }
    }

    /// Whether this system lets a program make such mounts for itself. Some do not (Ubuntu since
    /// 24.04, many containers).
    pub fn own_mounts() -> bool {
        static OWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *OWN.get_or_init(|| {
            let Ok(mounts) = Mounts::new(&[(std::path::Path::new("/tmp"), true)], None) else { return false };
            let mut probe = Command::new("/bin/sh");
            let quiet = std::process::Stdio::null;
            probe.args(["-c", ":"]).stdin(quiet()).stdout(quiet()).stderr(quiet());
            // SAFETY: `enter` is made for this place.
            unsafe { probe.pre_exec(move || mounts.enter()) };
            probe.status().is_ok_and(|s| s.success())
        })
    }

    /// Folders and files with their rights, and the mounts, that leave `kept` read-only.
    type Plan = (Vec<(std::path::PathBuf, u64)>, Vec<(std::path::PathBuf, bool)>);

    fn plan(sandbox: &Sandbox, kept: &Kept, rights: u64, own_mounts: bool) -> Result<Plan, String> {
        let whole: Vec<_> = sandbox.writable.iter().map(|p| (p.clone(), rights)).collect();
        if let Some(link) = &kept.link {
            return Err(format!("{} is a link, so it cannot be kept read-only", link.display()));
        }
        // An empty folder is no place for a repository until the user makes one there.
        let absent: Vec<_> = kept.absent.iter().filter(|a| a.kind != Kind::NoRepository).collect();
        if kept.readonly.is_empty() && absent.is_empty() {
            return Ok((whole, Vec::new()));
        }
        if own_mounts {
            let mut readonly = kept.readonly.clone();
            for a in absent {
                // A mount needs something to be put on.
                let root = outermost(sandbox, &a.path);
                let there = a.path.ancestors().skip(1).take_while(|p| Some(*p) != root).find(|p| p.exists());
                match (a.kind, there) {
                    (Kind::Submodule, Some(folder)) if a.path.parent() == Some(folder) => {
                        readonly.push(folder.to_path_buf());
                    }
                    (Kind::Hooks, Some(folder)) => readonly.push(folder.to_path_buf()),
                    (Kind::Hooks, None) => {
                        std::fs::create_dir_all(&a.path)
                            .map_err(|e| format!("the hooks folder {} is missing: {e}", a.path.display()))?;
                        readonly.push(a.path.clone());
                    }
                    _ => {
                        return Err(format!(
                            "Git outside the sandbox would read {}, which does not exist and could be planted",
                            a.path.display()
                        ));
                    }
                }
            }
            let above = kept.above.iter().filter(|p| p.exists() && !readonly.iter().any(|r| p.starts_with(r)));
            let mut binds: Vec<_> = above.map(|p| (p.clone(), false)).collect();
            binds.extend(readonly.into_iter().map(|p| (p, true)));
            binds.sort();
            binds.dedup();
            return Ok((whole, binds));
        }
        // Without mounts: a right on a folder holds for all below it, so the folders above a kept
        // place get none, and each other thing in them gets its own.
        let places: Vec<&std::path::Path> =
            kept.readonly.iter().map(|p| p.as_path()).chain(absent.iter().map(|a| a.path.as_path())).collect();
        let project = &sandbox.writable[0];
        let mut granted = Vec::new();
        for root in &sandbox.writable {
            if !places.iter().any(|p| p.starts_with(root)) {
                granted.push((root.clone(), rights));
            } else if root != project && project.starts_with(root) {
                return Err(format!(
                    "this Linux lets no program protect .git by itself, and the project is inside {}, which commands \
                     may write to",
                    root.display()
                ));
            } else {
                around(root, &places, rights, &mut granted)?;
            }
        }
        Ok((granted, Vec::new()))
    }

    fn around(
        folder: &std::path::Path,
        places: &[&std::path::Path],
        rights: u64,
        granted: &mut Vec<(std::path::PathBuf, u64)>,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(folder).map_err(|e| format!("cannot read {}: {e}", folder.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if places.contains(&path.as_path()) {
                continue;
            }
            if places.iter().any(|p| p.starts_with(&path)) {
                around(&path, places, rights, granted)?;
            } else if entry.file_type().is_ok_and(|t| t.is_dir()) {
                granted.push((path, rights));
            } else if entry.file_type().is_ok_and(|t| t.is_file()) {
                granted.push((path, WRITE_FILE | TRUNCATE));
            }
        }
        Ok(())
    }

    /// The ruleset, made in the parent: only the restriction itself happens in the child.
    fn ruleset(granted: &[(std::path::PathBuf, u64)], rights: u64) -> Result<OwnedFd, String> {
        let abi = abi();
        let scoped = if abi >= 6 { SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL } else { 0 };
        let attr = RulesetAttr { handled_access_fs: rights, handled_access_net: 0, scoped };
        // Older kernels take only the first field: pass the size they know.
        let size = if abi >= 6 { std::mem::size_of::<RulesetAttr>() } else { std::mem::size_of::<u64>() };
        // SAFETY: `attr` lives across the call, and `size` is no larger than it.
        let fd = unsafe { libc::syscall(SYS_CREATE_RULESET, &attr, size, 0u32) };
        if fd < 0 {
            return Err(format!("The sandbox could not be made: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a new descriptor the kernel just returned, owned here alone.
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        // Folders get every write right; a command's devices get writing to the file only.
        let file_rights = WRITE_FILE | TRUNCATE;
        // Never through a link that was put there since: a rule on its target would let the command
        // write to that.
        let mut paths: Vec<(&std::path::Path, u64, i32)> =
            granted.iter().map(|(p, r)| (p.as_path(), *r, libc::O_NOFOLLOW)).collect();
        for dev in ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"] {
            paths.push((std::path::Path::new(dev), file_rights, 0));
        }
        for dev in ["/dev/pts", "/dev/shm"] {
            paths.push((std::path::Path::new(dev), rights, 0));
        }
        for (path, allowed, follow) in paths {
            let c = c_path(path)?;
            // SAFETY: a valid C string; the descriptor is closed by OwnedFd.
            let raw = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC | follow) };
            if raw < 0 {
                continue;
            }
            // SAFETY: as above.
            let dir = unsafe { OwnedFd::from_raw_fd(raw) };
            let rule = PathBeneath { allowed_access: allowed, parent_fd: dir.as_raw_fd() };
            // SAFETY: `rule` lives across the call.
            let r = unsafe {
                libc::syscall(SYS_ADD_RULE, ruleset.as_raw_fd(), RULE_PATH_BENEATH, &rule as *const PathBeneath, 0u32)
            };
            if r < 0 {
                return Err(format!(
                    "The sandbox could not allow {}: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(ruleset)
    }

    /// Landlock cannot restrict file ownership or mode changes by path. Deny those syscalls
    /// in the sandbox, and deny io_uring so file and network requests cannot bypass the filters.
    fn syscall_filter(network: bool) -> Vec<libc::sock_filter> {
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xc000_00b7;
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        const ARCH: u32 = 0;
        const LD_W_ABS: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
        const JEQ_K: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
        const JGE_K: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
        const RET_K: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
        const ALLOW: u32 = 0x7fff_0000;
        const KILL: u32 = 0x8000_0000;
        let refuse = 0x0005_0000 | libc::EACCES as u32;
        let s = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        let mut filter = vec![
            s(LD_W_ABS, 0, 0, 4), // arch
            s(JEQ_K, 1, 0, ARCH),
            s(RET_K, 0, 0, KILL),
            s(LD_W_ABS, 0, 0, 0),        // syscall number
            s(JGE_K, 0, 1, 0x4000_0000), // x32's numbers, which would slip past the checks below
            s(RET_K, 0, 0, KILL),
        ];
        let mounts = [libc::SYS_mount, libc::SYS_umount2, libc::SYS_pivot_root, SYS_MOUNT_SETATTR];
        for call in std::iter::once(libc::SYS_io_uring_setup).chain(mounts) {
            filter.extend([s(JEQ_K, 0, 1, call as u32), s(RET_K, 0, 0, refuse)]);
        }
        if !network {
            filter.extend([
                s(JEQ_K, 0, 3, libc::SYS_socket as u32),
                s(LD_W_ABS, 0, 0, 16), // the first argument's low half: the address family
                s(JEQ_K, 1, 0, libc::AF_UNIX as u32),
                s(RET_K, 0, 0, refuse),
            ]);
        }
        filter.push(s(RET_K, 0, 0, ALLOW));
        filter
    }

    pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
        let kept = kept(sandbox);
        let own = !(kept.readonly.is_empty() && kept.absent.is_empty()) && own_mounts();
        command_with(sandbox, cmd, &kept, own)
    }

    /// Like [`command`], as on a system that lets no program make mounts of its own.
    #[cfg(feature = "fake")]
    pub fn command_without_mounts(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
        command_with(sandbox, cmd, &kept(sandbox), false)
    }

    fn command_with(sandbox: &Sandbox, mut cmd: Command, kept: &Kept, own: bool) -> Result<Command, String> {
        let rights = write_rights(abi());
        let (granted, binds) = plan(sandbox, kept, rights, own)?;
        let ruleset = ruleset(&granted, rights)?;
        let binds: Vec<_> = binds.iter().map(|(p, ro)| (p.as_path(), *ro)).collect();
        let mounts = (!binds.is_empty()).then(|| Mounts::new(&binds, cmd.get_current_dir())).transpose()?;
        let filter = syscall_filter(sandbox.network);
        // SAFETY: the closure only makes system calls on memory made before the fork.
        unsafe {
            cmd.pre_exec(move || {
                if let Some(mounts) = &mounts {
                    mounts.enter()?;
                }
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let prog = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr() as *mut _ };
                if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const _, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::syscall(SYS_RESTRICT_SELF, ruleset.as_raw_fd(), 0u32) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(cmd)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;

    use super::Sandbox;
    use super::keep::{Kept, kept};

    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

    pub fn available() -> Result<(), String> {
        if std::path::Path::new(SANDBOX_EXEC).is_file() {
            Ok(())
        } else {
            Err("This Mac has no /usr/bin/sandbox-exec, so commands cannot be sandboxed.".into())
        }
    }

    /// The profile: everything allowed but writing outside the writable folders and, without
    /// network, IP traffic. The folders come in as parameters, so no path is quoted into it.
    pub fn profile(sandbox: &Sandbox, kept: &Kept) -> String {
        let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n");
        for i in 0..sandbox.writable.len() {
            p.push_str(&format!("  (subpath (param \"W{i}\"))\n"));
        }
        p.push_str(
            "  (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\")\n  (regex #\"^/dev/tty\") \
             (regex #\"^/dev/fd/\") (literal \"/dev/ptmx\") (regex #\"^/dev/ttys\"))\n",
        );
        // The last rule that fits holds.
        for i in 0..kept.readonly.len() {
            p.push_str(&format!("(deny file-write* (subpath (param \"K{i}\")))\n"));
            p.push_str(&format!("(deny file-link (subpath (param \"K{i}\")))\n"));
        }
        for i in 0..kept.above.len() {
            p.push_str(&format!("(deny file-write-unlink (literal (param \"U{i}\")))\n"));
        }
        for absent in &kept.absent {
            p.push_str(&format!("(deny file-write* (regex #\"{}\"))\n", any_case(&absent.path)));
        }
        // Apple Events and Launch Services would start programs outside the sandbox.
        p.push_str(
            "(deny appleevent-send)\n(deny mach-lookup (global-name \"com.apple.coreservices.launchservicesd\") \
             (global-name \"com.apple.coreservices.appleevents\"))\n",
        );
        if !sandbox.network {
            p.push_str(
                "(deny network-outbound (remote ip \"*:*\"))\n(deny network-inbound (local ip \"*:*\"))\n(deny network-bind (local ip \"*:*\"))\n",
            );
        }
        p
    }

    /// A pattern for `path` and all below it, in any case: nothing is there yet, so its name on
    /// the disk would be the one the command gives it, and most Macs take `.GIT` for `.git`.
    fn any_case(path: &std::path::Path) -> String {
        let mut out = String::from("^");
        for c in path.to_string_lossy().chars() {
            match c {
                'a'..='z' | 'A'..='Z' => {
                    out.push_str(&format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()));
                }
                '/' | '_' | '-' | ' ' | '0'..='9' => out.push(c),
                // Also a quote, which would end the pattern.
                '"' | '\\' => out.push('.'),
                c if c.is_ascii() => {
                    out.push('\\');
                    out.push(c);
                }
                // The system may spell it otherwise.
                _ => out.push_str(".+"),
            }
        }
        out.push_str("(/|$)");
        out
    }

    pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
        let kept = kept(sandbox);
        let mut out = Command::new(SANDBOX_EXEC);
        out.arg("-p").arg(profile(sandbox, &kept));
        for (letter, paths) in [("W", &sandbox.writable), ("K", &kept.readonly), ("U", &kept.above)] {
            for (i, path) in paths.iter().enumerate() {
                let mut d = std::ffi::OsString::from(format!("{letter}{i}="));
                d.push(path.as_os_str());
                out.arg("-D").arg(d);
            }
        }
        out.arg(cmd.get_program()).args(cmd.get_args()).stdin(std::process::Stdio::null());
        if let Some(dir) = cmd.get_current_dir() {
            out.current_dir(dir);
        }
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => out.env(k, v),
                None => out.env_remove(k),
            };
        }
        Ok(out)
    }
}

#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use std::process::Command;

    use super::Sandbox;

    pub fn available() -> Result<(), String> {
        Err("The sandbox is not built for Windows yet, so auto mode is not offered.".into())
    }

    pub fn command(_sandbox: &Sandbox, _cmd: Command) -> Result<Command, String> {
        Err(available().unwrap_err())
    }
}

#[cfg(test)]
mod override_tests {
    use super::*;

    #[test]
    fn injected_override_controls_availability_and_launcher_without_touching_host() {
        {
            let _guard = testing::SandboxOverride::unavailable("injected unavailable");
            assert_eq!(available().unwrap_err(), "injected unavailable");
            assert_eq!(cached_availability(), Availability::Unavailable("injected unavailable".into()));
            let sb = Sandbox::for_folder(&std::env::temp_dir(), false);
            assert!(command(&sb, Command::new("echo")).is_err());
            assert_eq!(
                prepare_command(&sb, Command::new("echo")).err(),
                Some(SandboxRefusal::Preparation { reason: "injected unavailable".into() })
            );
        }
        {
            // Ready without an injected launcher still refuses to invoke the host sandbox.
            let _guard = testing::SandboxOverride::availability(Availability::Ready);
            assert!(available().is_ok());
            assert_eq!(cached_availability(), Availability::Ready);
            let sb = Sandbox::for_folder(&std::env::temp_dir(), false);
            assert!(prepare_command(&sb, Command::new("echo")).is_err());
        }
        {
            let _guard = testing::SandboxOverride::ready_with_launcher(|_sb, cmd| {
                Ok(PreparedCommand { command: cmd, launcher_status: None, container_record: None })
            });
            assert!(available().is_ok());
            let sb = Sandbox::for_folder(&std::env::temp_dir(), true);
            assert!(prepare_command(&sb, Command::new("echo")).is_ok());
        }
    }
}
