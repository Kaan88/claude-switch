//! The sandbox Bash runs in when a tab is in auto mode (roadmap M6, decision E11): the tab's folder
//! and the temporary folders are writable, everything else is read-only, and the network is off
//! unless the tab allows it. Reading is not limited.
//!
//! - **Linux:** Landlock for files (kernel 5.13 or later) and a seccomp filter that refuses IP
//!   sockets, both set in the child before it runs the shell. Nothing to install.
//! - **macOS:** `/usr/bin/sandbox-exec` with a profile written here.
//! - **Windows:** not built yet; auto mode is not offered.
//!
//! Known limits: a Unix socket stays reachable (on Linux and macOS), so a program that talks to a
//! local daemon through one (Docker's, for one) is not stopped by the sandbox.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What a sandboxed command may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Folders the command may write in, with what is under them.
    pub writable: Vec<PathBuf>,
    /// IP sockets are allowed.
    pub network: bool,
}

impl Sandbox {
    /// The tab's folder and the temporary folders writable.
    pub fn for_folder(cwd: &Path, network: bool) -> Sandbox {
        let mut writable = vec![cwd.to_path_buf(), std::env::temp_dir()];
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
        Sandbox { writable: seen, network }
    }
}

/// Whether commands can be sandboxed on this system; the reason when they cannot. Checked once.
pub fn available() -> Result<(), String> {
    static AVAILABLE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    AVAILABLE.get_or_init(imp::available).clone()
}

/// `cmd` made to run inside `sandbox`. Fails when the sandbox cannot be set up, so a command
/// never runs unsandboxed by mistake.
pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
    available()?;
    imp::command(sandbox, cmd)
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

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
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
            n if n >= 1 => Ok(()),
            _ => Err("This Linux has no Landlock (kernel 5.13 or later, with Landlock on), so commands \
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
        let rights = write_rights(abi());
        let attr = RulesetAttr { handled_access_fs: rights };
        // SAFETY: `attr` lives across the call and its size is passed.
        let fd = unsafe { libc::syscall(SYS_CREATE_RULESET, &attr, std::mem::size_of::<RulesetAttr>(), 0u32) };
        if fd < 0 {
            return Err(format!("The sandbox could not be made: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a new descriptor the kernel just returned, owned here alone.
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let mut paths: Vec<&std::path::Path> = sandbox.writable.iter().map(|p| p.as_path()).collect();
        // A command writes its output to /dev/null and the terminal's devices.
        paths.push(std::path::Path::new("/dev"));
        for path in paths {
            let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "A folder name has a NUL in it.")?;
            // SAFETY: a valid C string; the descriptor is closed by OwnedFd.
            let raw = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if raw < 0 {
                continue;
            }
            // SAFETY: as above.
            let dir = unsafe { OwnedFd::from_raw_fd(raw) };
            let rule = PathBeneath { allowed_access: rights, parent_fd: dir.as_raw_fd() };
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

    /// A seccomp filter: `socket` for IPv4 and IPv6 fails with EACCES, and so does
    /// `io_uring_setup`, whose rings can open sockets past the filter.
    fn no_network_filter() -> Vec<libc::sock_filter> {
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
        vec![
            s(LD_W_ABS, 0, 0, 4), // arch
            s(JEQ_K, 1, 0, ARCH),
            s(RET_K, 0, 0, KILL),
            s(LD_W_ABS, 0, 0, 0),        // syscall number
            s(JGE_K, 0, 1, 0x4000_0000), // x32's numbers, which would slip past the checks below
            s(RET_K, 0, 0, KILL),
            s(JEQ_K, 0, 1, libc::SYS_io_uring_setup as u32),
            s(RET_K, 0, 0, refuse),
            s(JEQ_K, 0, 4, libc::SYS_socket as u32),
            s(LD_W_ABS, 0, 0, 16), // the first argument's low half: the address family
            s(JEQ_K, 1, 0, libc::AF_INET as u32),
            s(JEQ_K, 0, 1, libc::AF_INET6 as u32),
            s(RET_K, 0, 0, refuse),
            s(RET_K, 0, 0, ALLOW),
        ]
    }

    pub fn command(sandbox: &Sandbox, mut cmd: Command) -> Result<Command, String> {
        let ruleset = ruleset(sandbox)?;
        let filter = (!sandbox.network).then(no_network_filter);
        // SAFETY: the closure only makes system calls on memory made before the fork.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(filter) = &filter {
                    let prog = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr() as *mut _ };
                    if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const _, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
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
    /// network, IP traffic. The folders come in as parameters, so no path is quoted into it.
    pub fn profile(sandbox: &Sandbox) -> String {
        let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n");
        for i in 0..sandbox.writable.len() {
            p.push_str(&format!("  (subpath (param \"W{i}\"))\n"));
        }
        p.push_str(
            "  (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\")\n  (regex #\"^/dev/tty\") \
             (regex #\"^/dev/fd/\") (literal \"/dev/ptmx\") (regex #\"^/dev/ttys\"))\n",
        );
        if !sandbox.network {
            p.push_str(
                "(deny network-outbound (remote ip \"*:*\"))\n(deny network-inbound (local ip \"*:*\"))\n(deny network-bind (local ip \"*:*\"))\n",
            );
        }
        p
    }

    pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
        let mut out = Command::new(SANDBOX_EXEC);
        out.arg("-p").arg(profile(sandbox));
        for (i, w) in sandbox.writable.iter().enumerate() {
            let mut d = std::ffi::OsString::from(format!("W{i}="));
            d.push(w.as_os_str());
            out.arg("-D").arg(d);
        }
        out.arg(cmd.get_program()).args(cmd.get_args());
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

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
