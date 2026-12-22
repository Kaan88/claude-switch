//! The sandbox Bash runs in when a tab is in auto mode (roadmap M6, decision E11): the tab's folder
//! and the temporary folders are writable, everything else is read-only, and outbound network is
//! limited to auto mode's site list (Windows and macOS) or off (Linux) unless the tab allows all
//! network. The Windows policy also protects project metadata.
//!
//! - **Linux:** Landlock for files (ABI 3, kernel 6.2 or later, so truncating is covered too) and
//!   a seccomp filter that allows only Unix sockets, both set in the child before it runs the shell.
//!   Where Landlock has scoping (ABI 6, kernel 6.12), abstract Unix sockets and signals to
//!   processes outside the sandbox are refused too. Nothing to install.
//! - **macOS:** `/usr/bin/sandbox-exec` with a profile written here (pinning outbound IP to Switch's
//!   localhost filtering proxy when full network is off).
//! - **Windows:** Microsoft MXC ProcessContainer only, pinning outbound traffic to Switch's
//!   localhost filtering proxy when full network is off. Off pending owner approval.
//!
//! Known limits: a Unix socket file stays reachable, so a program that talks to a local daemon
//! through one (Docker's, systemd's user bus) is not stopped by the sandbox itself; the commands
//! that do that ask even in auto mode ([`crate::rules`]). Changing a file's mode or owner outside
//! the folder is not limited on Linux.

use std::path::{Path, PathBuf};
use std::process::Command;

pub mod allowlist;
pub mod proxy;

/// What a sandboxed command may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Folders the command may write in, with what is under them.
    pub writable: Vec<PathBuf>,
    /// Unrestricted IP sockets are allowed (no filtering proxy).
    pub network: bool,
    /// Extra allowed host patterns for auto mode's site list when `network` is false.
    pub extra_sites: Vec<String>,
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

impl SandboxRefusal {
    /// Formats this structured outcome using the exact policy text of `platform`.
    /// Untrusted command output (`PossibleHint`) never recommends widening permissions.
    pub fn render(&self, platform: SandboxPlatform, network: bool, unattended: bool, repeated: bool) -> String {
        let sys = platform.label();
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
                        "Note: this command ran in the Windows sandbox with network limited to auto mode's site list \
                         (package registries, Git hosts, and toolchains). The output mentions a network or proxy \
                         error, which may come from the sandbox or from the command itself."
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
                                " If this is a trusted build cache folder, the user can allow it under Settings › \
                                 Native agent › Folders that commands may also write to in auto mode."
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
                                ""
                            }
                        );
                    }
                    (SandboxPlatform::Linux, _) => {
                        "Note: this command ran in the Linux sandbox, where only the working folder and temporary \
                         folders are writable. The output mentions a permission error, which may come from the \
                         sandbox or from the command itself."
                    }
                    (SandboxPlatform::MacOs, SandboxHint::NetworkOff) if !network => {
                        "Note: this command ran in the macOS sandbox with network limited to auto mode's site list \
                         (package registries, Git hosts, and toolchains). The output mentions a network or proxy \
                         error, which may come from the sandbox or from the command itself."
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
                                ""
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
    /// Localhost filtering proxy alive only while this command runs (when network is limited to
    /// auto mode's site list).
    pub proxy: Option<proxy::ProxyGuard>,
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
        Sandbox { writable: seen, network, extra_sites: Vec::new() }
    }

    /// Attaches validated extra host patterns allowed by auto mode's site-list proxy.
    pub fn with_extra_sites(mut self, extra_sites: &[String]) -> Self {
        self.extra_sites = extra_sites.to_vec();
        self
    }
}

/// Validates a user-chosen folder for "Folders that commands may also write to in auto mode" (C1).
/// Never allows a drive/filesystem root, a private folder, or a parent of a private folder.
pub fn validate_extra_writable_folder(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Choose an existing folder.".into());
    }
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
    #[cfg(target_os = "macos")]
    {
        imp::prepare_command(sandbox, cmd).map_err(|reason| SandboxRefusal::Preparation { reason })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        imp::command(sandbox, cmd)
            .map(|command| PreparedCommand { command, launcher_status: None, container_record: None, proxy: None })
            .map_err(|reason| SandboxRefusal::Preparation { reason })
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    use super::Sandbox;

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

    /// The ruleset, made in the parent: only the restriction itself happens in the child.
    fn ruleset(sandbox: &Sandbox) -> Result<OwnedFd, String> {
        let abi = abi();
        let rights = write_rights(abi);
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
        let mut paths: Vec<(&std::path::Path, u64)> = sandbox.writable.iter().map(|p| (p.as_path(), rights)).collect();
        for dev in ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"] {
            paths.push((std::path::Path::new(dev), file_rights));
        }
        for dev in ["/dev/pts", "/dev/shm"] {
            paths.push((std::path::Path::new(dev), rights));
        }
        for (path, allowed) in paths {
            let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "A folder name has a NUL in it.")?;
            // SAFETY: a valid C string; the descriptor is closed by OwnedFd.
            let raw = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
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
        filter.extend([s(JEQ_K, 0, 1, libc::SYS_io_uring_setup as u32), s(RET_K, 0, 0, refuse)]);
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

    pub fn command(sandbox: &Sandbox, mut cmd: Command) -> Result<Command, String> {
        let ruleset = ruleset(sandbox)?;
        let filter = syscall_filter(sandbox.network);
        // SAFETY: the closure only makes system calls on memory made before the fork.
        unsafe {
            cmd.pre_exec(move || {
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

    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

    pub fn available() -> Result<(), String> {
        if std::path::Path::new(SANDBOX_EXEC).is_file() {
            Ok(())
        } else {
            Err("This Mac has no /usr/bin/sandbox-exec, so commands cannot be sandboxed.".into())
        }
    }

    /// The profile: everything allowed but writing outside the writable folders and, without
    /// unrestricted network, IP traffic (pinning only the localhost filtering proxy port when given).
    pub fn profile(sandbox: &Sandbox) -> String {
        profile_with_proxy(sandbox, None)
    }

    fn profile_with_proxy(sandbox: &Sandbox, proxy_port: Option<u16>) -> String {
        let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n");
        for i in 0..sandbox.writable.len() {
            p.push_str(&format!("  (subpath (param \"W{i}\"))\n"));
        }
        p.push_str(
            "  (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\")\n  (regex #\"^/dev/tty\") \
             (regex #\"^/dev/fd/\") (literal \"/dev/ptmx\") (regex #\"^/dev/ttys\"))\n",
        );
        // Apple Events and Launch Services would start programs outside the sandbox.
        p.push_str(
            "(deny appleevent-send)\n(deny mach-lookup (global-name \"com.apple.coreservices.launchservicesd\") \
             (global-name \"com.apple.coreservices.appleevents\"))\n",
        );
        if !sandbox.network {
            p.push_str(
                "(deny network-outbound (remote ip \"*:*\"))\n(deny network-inbound (local ip \"*:*\"))\n(deny network-bind (local ip \"*:*\"))\n",
            );
            if let Some(port) = proxy_port {
                p.push_str(&format!("(allow network-outbound (remote ip \"localhost:{port}\"))\n"));
            }
        }
        p
    }

    pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
        command_with_proxy(sandbox, cmd, None, None)
    }

    pub fn prepare_command(sandbox: &Sandbox, cmd: Command) -> Result<super::PreparedCommand, String> {
        let proxy = if sandbox.network {
            None
        } else {
            let allowlist = super::allowlist::Allowlist::with_extra(&sandbox.extra_sites)?;
            Some(super::proxy::ProxyGuard::start(allowlist)?)
        };
        let port = proxy.as_ref().map(super::proxy::ProxyGuard::port);
        let url = proxy.as_ref().map(super::proxy::ProxyGuard::url);
        let command = command_with_proxy(sandbox, cmd, port, url.as_deref())?;
        Ok(super::PreparedCommand { command, launcher_status: None, container_record: None, proxy })
    }

    fn command_with_proxy(
        sandbox: &Sandbox,
        cmd: Command,
        proxy_port: Option<u16>,
        proxy_url: Option<&str>,
    ) -> Result<Command, String> {
        let mut out = Command::new(SANDBOX_EXEC);
        out.arg("-p").arg(profile_with_proxy(sandbox, proxy_port));
        for (i, w) in sandbox.writable.iter().enumerate() {
            let mut d = std::ffi::OsString::from(format!("W{i}="));
            d.push(w.as_os_str());
            out.arg("-D").arg(d);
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
        if let Some(url) = proxy_url {
            super::proxy::apply_proxy_env_cmd(&mut out, url);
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
                Ok(PreparedCommand { command: cmd, launcher_status: None, container_record: None, proxy: None })
            });
            assert!(available().is_ok());
            let sb = Sandbox::for_folder(&std::env::temp_dir(), true);
            assert!(prepare_command(&sb, Command::new("echo")).is_ok());
        }
    }
}
