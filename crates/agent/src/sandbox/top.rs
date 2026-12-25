//! Files directly in a folder that Landlock has to close (Linux, a tab's Sandbox mode).
//!
//! A Landlock right on a folder holds for all below it, so the project folder can get none: with it
//! a command could also make a `.git`. Instead the kernel hands each call of the command that opens
//! a file for writing, renames one or removes one to Switch (seccomp's user notification, no rights
//! needed). Switch does what was asked itself where it is about an ordinary file directly in a
//! closed folder, under a name that is not protected. All else goes on as it would without this,
//! and Landlock decides.
//!
//! Why this takes no protection away:
//! - What Switch leaves alone the kernel carries out under Landlock. A command that changes its
//!   call meanwhile gains nothing by it.
//! - What Switch does, it does with its own copy of the name, one name without a `/`, in a folder
//!   it holds open and knows by its number. It follows no link and touches regular files only.
//! - The names it refuses hold for as long as a process of the command lives, also one that
//!   outlives the command. When Switch goes, such calls fail.
//!
//! What it trusts, and why:
//! - The kernel: that a command cannot take off the filter or Landlock, nor get at the end that
//!   answers. That end is closed in the child before the command's program starts.
//! - Of a call, its numbers, which the kernel copied. The name in the command's memory may change at
//!   any time, so it is read once and only that copy is used. Whose memory, folder and umask it read
//!   Switch knows by asking, after reading, whether the call still waits ([`IOCTL_ID_VALID`]).
//! - [`Kept`], for what is protected. A folder made or put there since is not in it, so Switch does
//!   nothing there.
//! - Other programs of the user, not to work against it: Switch has the user's rights, as they have.
//!   What they change between a look and the act can cost an ordinary file, as without Switch.
//!
//! What it does not see: limits that a command sets for its own children (its own Landlock rules, or
//! a view in which the project is read-only). For ordinary files directly in a closed folder those
//! do not hold here. This sandbox's own limits do.
//!
//! Folders stay out: what is in a new one needs a Landlock right, and none can be added to a
//! command that runs. So the usual build folders are made before it starts ([`make_build_folders`]).

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::keep::{Kept, innermost};
use super::scan;

const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
const FLAG_NEW_LISTENER: libc::c_ulong = 1 << 3;
/// Once Switch has a call, only the end of the process interrupts it: none is done twice.
const FLAG_WAIT_KILLABLE_RECV: libc::c_ulong = 1 << 5;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;
const RESP_CONTINUE: u32 = 1;
const ADDFD_SEND: u32 = 1 << 1;
const IOCTL_RECV: u32 = 0xc050_2100;
const IOCTL_SEND: u32 = 0xc018_2101;
const IOCTL_ID_VALID: u32 = 0x4008_2102;
const IOCTL_ADDFD: u32 = 0x4018_2103;

/// What musl's programs add to each open.
#[cfg(target_arch = "aarch64")]
const LARGEFILE: i32 = 0o400_000;
#[cfg(not(target_arch = "aarch64"))]
const LARGEFILE: i32 = 0o100_000;

const PATH_MAX: usize = 4096;
/// Names that make a folder a repository without a `.git`.
const BARE: &[&str] = &["head", "objects", "refs", "commondir", "gitdir"];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Notif {
    id: u64,
    pid: u32,
    flags: u32,
    nr: i32,
    arch: u32,
    instruction_pointer: u64,
    args: [u64; 6],
}

#[repr(C)]
struct Resp {
    id: u64,
    val: i64,
    error: i32,
    flags: u32,
}

#[repr(C)]
struct AddFd {
    id: u64,
    flags: u32,
    srcfd: u32,
    newfd: u32,
    newfd_flags: u32,
}

/// The part of the filter that hands calls to Switch. It starts and ends with the call's number
/// loaded.
pub(super) fn handed_over() -> Vec<libc::sock_filter> {
    const LD_W_ABS: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const JEQ_K: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const JSET_K: u16 = (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16;
    const RET_K: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
    const ALLOW: u32 = 0x7fff_0000;
    let s = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let writes = (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT) as u32;
    // Each with the place of its flags (their low half) among the arguments.
    #[cfg(target_arch = "x86_64")]
    let opens = [(libc::SYS_openat, 32), (libc::SYS_open, 24)];
    #[cfg(not(target_arch = "x86_64"))]
    let opens = [(libc::SYS_openat, 32)];
    #[cfg(target_arch = "x86_64")]
    let old = [libc::SYS_creat, libc::SYS_rename, libc::SYS_unlink];
    #[cfg(not(target_arch = "x86_64"))]
    let old = [];
    let mut out = Vec::new();
    for (call, flags) in opens {
        out.extend([
            s(JEQ_K, 0, 4, call as u32),
            s(LD_W_ABS, 0, 0, flags),
            s(JSET_K, 0, 1, writes),
            s(RET_K, 0, 0, RET_USER_NOTIF),
            s(RET_K, 0, 0, ALLOW),
        ]);
    }
    for call in [libc::SYS_renameat, libc::SYS_renameat2, libc::SYS_unlinkat].into_iter().chain(old) {
        out.extend([s(JEQ_K, 0, 1, call as u32), s(RET_K, 0, 0, RET_USER_NOTIF)]);
    }
    out
}

/// The end of a command's side: made before the fork, used after it.
pub(super) struct Handover(OwnedFd);

impl Handover {
    /// Sets `filter` for this process and sends Switch the end that hears of its calls. Between
    /// fork and exec: system calls only. `false`: the system does not let it, and no filter is set.
    pub(super) fn set(&self, filter: &libc::sock_fprog) -> std::io::Result<bool> {
        // SAFETY: `filter` and what is on this stack live across the calls.
        unsafe {
            let flags = FLAG_NEW_LISTENER | FLAG_WAIT_KILLABLE_RECV;
            let filter = std::ptr::from_ref(filter);
            let listener = libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, flags, filter) as RawFd;
            if listener < 0 {
                return Ok(false);
            }
            let mut byte = 1u8;
            let mut part = libc::iovec { iov_base: (&raw mut byte).cast(), iov_len: 1 };
            // Aligned as a control message has to be.
            let mut room = [0u64; 8];
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut part;
            message.msg_iovlen = 1;
            message.msg_control = room.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as _;
            let head = libc::CMSG_FIRSTHDR(&message);
            (*head).cmsg_level = libc::SOL_SOCKET;
            (*head).cmsg_type = libc::SCM_RIGHTS;
            (*head).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
            libc::CMSG_DATA(head).cast::<RawFd>().write_unaligned(listener);
            let sent = libc::sendmsg(self.0.as_raw_fd(), &message, libc::MSG_NOSIGNAL);
            let result = if sent == 1 { Ok(true) } else { Err(std::io::Error::last_os_error()) };
            libc::close(listener);
            result
        }
    }
}

/// Which folder this is, whatever its name. With the time it was made: once a folder is deleted, the
/// next one made may get its number.
type Number = (u64, u64, Option<std::time::SystemTime>);

fn number(meta: &std::fs::Metadata) -> Number {
    (meta.dev(), meta.ino(), meta.created().ok())
}

/// The closed folders, with the names in each that stay as they are ([`plain`]).
type Folders = HashMap<Number, HashSet<String>>;

/// Starts to answer the calls of one command, for as long as a process of it lives. `None` where
/// there is nothing to answer for.
pub(super) fn answer_for(kept: &Kept) -> Option<Handover> {
    let folders = folders(kept);
    if folders.is_empty() {
        return None;
    }
    let mut ends = [0; 2];
    // SAFETY: room for two descriptors, owned here alone from then on.
    let (ours, theirs) = unsafe {
        if libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, ends.as_mut_ptr()) != 0 {
            return None;
        }
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    let answer = move || {
        // Ends without one where the command was never started or its filter could not be set.
        let listener = received(&ours);
        // A second process from the same `Command` would wait for answers for ever: it fails to start.
        drop(ours);
        if let Some(listener) = listener {
            serve(&listener, &folders);
        }
    };
    std::thread::Builder::new().name("cs-sandbox-files".into()).spawn(answer).ok()?;
    Some(Handover(theirs))
}

/// The folders that `kept` closes, but for those that are themselves in a protected place.
fn folders(kept: &Kept) -> Folders {
    let mut out = Folders::new();
    let places: Vec<&PathBuf> =
        kept.readonly.iter().chain(&kept.absent).chain(&kept.above).chain(&kept.roots).collect();
    for folder in kept.roots.iter().chain(&kept.above) {
        let is_root = kept.roots.contains(folder);
        let root = innermost(&kept.roots, folder);
        let protected = kept.readonly.iter().any(|k| folder.starts_with(k) && innermost(&kept.roots, k) == root);
        // A repository without a `.git` has its files here.
        if (!is_root && protected) || scan::is_bare(folder) {
            continue;
        }
        // Through a link it has another name, by which it may not look protected. Where the link
        // leads is among these by itself.
        if std::fs::canonicalize(folder).ok().as_ref() != Some(folder) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(folder) else { continue };
        if !meta.is_dir() {
            continue;
        }
        let names = places.iter().filter_map(|p| p.strip_prefix(folder).ok()?.components().next());
        out.entry(number(&meta)).or_default().extend(names.map(|name| plain(name.as_os_str())));
    }
    out
}

/// `name` as the most forgiving file system would compare it: without case, without what some
/// leave out or drop at the end. Different names may become one; then both are refused.
fn plain(name: &OsStr) -> String {
    let text = name.to_string_lossy();
    let text = text.split(':').next().unwrap_or("");
    let mut ascii = String::with_capacity(text.len());
    for c in text.chars() {
        // Those that are letters of ASCII in another case.
        ascii.push_str(match c {
            '\u{17f}' => "s",
            '\u{212a}' => "k",
            '\u{131}' => "i",
            '\u{df}' | '\u{1e9e}' => "ss",
            '\u{fb00}' => "ff",
            '\u{fb01}' => "fi",
            '\u{fb02}' => "fl",
            '\u{fb03}' => "ffi",
            '\u{fb04}' => "ffl",
            '\u{fb05}' | '\u{fb06}' => "st",
            c => {
                ascii.extend(c.is_ascii().then(|| c.to_ascii_lowercase()));
                continue;
            }
        });
    }
    ascii.trim_end_matches(['.', ' ']).to_owned()
}

fn may_change(refused: &HashSet<String>, name: &OsStr) -> bool {
    let plain = plain(name);
    // A short name (`GIT~1`) may stand for any other.
    let short = plain.as_bytes().windows(2).any(|two| two[0] == b'~' && two[1].is_ascii_digit());
    !short
        && !refused.contains(&plain)
        && !BARE.contains(&plain.as_str())
        && !scan::is_git_name(&plain)
        && crate::path_policy::protected_name(OsStr::new(&plain)).is_none()
}

fn received(from: &OwnedFd) -> Option<OwnedFd> {
    // SAFETY: what is on this stack lives across the calls; the descriptor is new and owned here.
    unsafe {
        let mut byte = 0u8;
        let mut part = libc::iovec { iov_base: (&raw mut byte).cast(), iov_len: 1 };
        let mut room = [0u64; 8];
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &raw mut part;
        message.msg_iovlen = 1;
        message.msg_control = room.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&room) as _;
        let got = loop {
            let got = libc::recvmsg(from.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC);
            if got >= 0 || errno() != libc::EINTR {
                break got;
            }
        };
        let head = libc::CMSG_FIRSTHDR(&message);
        if got != 1 || head.is_null() || (*head).cmsg_type != libc::SCM_RIGHTS {
            return None;
        }
        Some(OwnedFd::from_raw_fd(libc::CMSG_DATA(head).cast::<RawFd>().read_unaligned()))
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

fn call<T>(fd: &OwnedFd, request: u32, value: &mut T) -> Result<i32, i32> {
    // SAFETY: each request takes a pointer to the structure it is called with here.
    let result = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, std::ptr::from_mut(value)) };
    if result < 0 { Err(errno()) } else { Ok(result) }
}

/// What becomes of a call.
enum Answer {
    /// The kernel carries it out, under Landlock.
    GoOn,
    Done(Result<(), i32>),
    /// The command gets this file, closed on exec or not.
    File(OwnedFd, bool),
}

/// Until the last process of the command is gone.
fn serve(listener: &OwnedFd, folders: &Folders) {
    loop {
        let mut wait = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one structure that lives across the call.
        if unsafe { libc::poll(&mut wait, 1, -1) } < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            return;
        }
        if wait.revents & libc::POLLIN == 0 {
            return;
        }
        let mut notif = Notif::default();
        match call(listener, IOCTL_RECV, &mut notif) {
            Ok(_) => {}
            // The process was ended meanwhile.
            Err(libc::ENOENT | libc::EINTR) => continue,
            Err(_) => return,
        }
        let answer = answer(listener, folders, &notif).unwrap_or(Answer::GoOn);
        let (error, flags) = match answer {
            Answer::GoOn => (0, RESP_CONTINUE),
            Answer::Done(result) => (result.err().map_or(0, |e| -e), 0),
            Answer::File(file, cloexec) => {
                let mut add = AddFd {
                    id: notif.id,
                    flags: ADDFD_SEND,
                    srcfd: file.as_raw_fd() as u32,
                    newfd: 0,
                    newfd_flags: if cloexec { libc::O_CLOEXEC as u32 } else { 0 },
                };
                match call(listener, IOCTL_ADDFD, &mut add) {
                    Ok(_) => continue,
                    Err(e) => (-e, 0),
                }
            }
        };
        let _ = call(listener, IOCTL_SEND, &mut Resp { id: notif.id, val: 0, error, flags });
    }
}

/// `None`: not for Switch.
fn answer(listener: &OwnedFd, folders: &Folders, n: &Notif) -> Option<Answer> {
    let arg = |i: usize| n.args[i];
    let place = |dir: i32, path: u64| Place::of(n.pid, dir, path, folders);
    // Asked again after each look at the process: until then its number may have become another's.
    let still = || call(listener, IOCTL_ID_VALID, &mut n.id.clone()).is_ok();
    // The older calls are the newer ones with less said.
    #[cfg(target_arch = "x86_64")]
    let here = libc::AT_FDCWD as u64;
    #[cfg(target_arch = "x86_64")]
    let creat = (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC) as u64;
    let (nr, args) = match libc::c_long::from(n.nr) {
        #[cfg(target_arch = "x86_64")]
        libc::SYS_open => (libc::SYS_openat, [here, arg(0), arg(1), arg(2), 0]),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_creat => (libc::SYS_openat, [here, arg(0), creat, arg(1), 0]),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_rename => (libc::SYS_renameat2, [here, arg(0), here, arg(1), 0]),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_unlink => (libc::SYS_unlinkat, [here, arg(0), 0, 0, 0]),
        libc::SYS_renameat => (libc::SYS_renameat2, [arg(0), arg(1), arg(2), arg(3), 0]),
        nr => (nr, [arg(0), arg(1), arg(2), arg(3), arg(4)]),
    };
    match nr {
        libc::SYS_openat => {
            let at = place(args[0] as i32, args[1])?.closed()?;
            let umask = umask(n.pid)?;
            still().then(|| at.open(args[2] as i32, args[3] as u32 & !umask))?
        }
        libc::SYS_unlinkat => {
            let at = place(args[0] as i32, args[1])?.closed()?;
            (args[2] as i32 == 0 && still() && at.is_file()).then(|| Answer::Done(at.remove()))
        }
        libc::SYS_renameat2 => {
            let (from, to) = (place(args[0] as i32, args[1])?, place(args[2] as i32, args[3])?);
            let flags = args[4] as u32;
            if flags & !libc::RENAME_NOREPLACE != 0 || !still() {
                return None;
            }
            match (from, to) {
                (Place::Closed(from), Place::Closed(to)) => {
                    let onto = to.kind();
                    (from.is_file() && matches!(onto, None | Some(libc::S_IFREG)))
                        .then(|| Answer::Done(from.rename(&to, flags)))
                }
                // As between two disks: programs then copy the file and remove the old one.
                (Place::Closed(from), Place::Elsewhere(to)) | (Place::Elsewhere(from), Place::Closed(to)) => {
                    (from.is_file() && matches!(to.kind(), None | Some(libc::S_IFREG)))
                        .then_some(Answer::Done(Err(libc::EXDEV)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// A name in a folder that is held open.
struct At {
    folder: OwnedFd,
    name: CString,
}

enum Place {
    /// Directly in a closed folder, under a name that a command may use.
    Closed(At),
    Elsewhere(At),
}

impl Place {
    fn closed(self) -> Option<At> {
        match self {
            Place::Closed(at) => Some(at),
            Place::Elsewhere(_) => None,
        }
    }

    /// Where `path`, a text of process `pid`, leads from its open folder `dir`. `None` also for a
    /// protected name.
    fn of(pid: u32, dir: i32, path: u64, folders: &Folders) -> Option<Place> {
        let path = text_of(pid, path)?;
        let (parent, name) = match path.iter().rposition(|c| *c == b'/') {
            Some(at) => (&path[..=at], &path[at + 1..]),
            None => (&path[..0], &path[..]),
        };
        if matches!(name, b"" | b"." | b"..") {
            return None;
        }
        let open = |from: RawFd, path: &[u8]| -> Option<OwnedFd> {
            let path = CString::new(path).ok()?;
            // SAFETY: a valid C string; the descriptor is new and owned here.
            unsafe {
                let fd = libc::openat(from, path.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC);
                (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
            }
        };
        // `/proc/self` would be Switch's own.
        if parent.starts_with(b"/proc/") {
            return None;
        }
        let folder = if parent.starts_with(b"/") {
            open(libc::AT_FDCWD, parent)?
        } else {
            let base = if dir == libc::AT_FDCWD { format!("/proc/{pid}/cwd") } else { format!("/proc/{pid}/fd/{dir}") };
            let base = open(libc::AT_FDCWD, base.as_bytes())?;
            if parent.is_empty() { base } else { open(base.as_raw_fd(), parent)? }
        };
        let folder = std::fs::File::from(folder);
        let number = number(&folder.metadata().ok()?);
        let at = At { folder: folder.into(), name: CString::new(name).ok()? };
        match folders.get(&number) {
            Some(refused) => may_change(refused, OsStr::from_bytes(name)).then_some(Place::Closed(at)),
            None => Some(Place::Elsewhere(at)),
        }
    }
}

impl At {
    fn stat(&self) -> Option<libc::stat> {
        // SAFETY: a zeroed structure that the call fills, and a valid C string.
        unsafe {
            let mut meta: libc::stat = std::mem::zeroed();
            let r = libc::fstatat(self.folder.as_raw_fd(), self.name.as_ptr(), &mut meta, libc::AT_SYMLINK_NOFOLLOW);
            // Without a name it was removed while the system looked, so nothing is there.
            (r == 0 && meta.st_nlink > 0).then_some(meta)
        }
    }

    /// The kind of file there is, a link being one of its own.
    fn kind(&self) -> Option<libc::mode_t> {
        self.stat().map(|meta| meta.st_mode & libc::S_IFMT)
    }

    fn is_file(&self) -> bool {
        self.kind() == Some(libc::S_IFREG)
    }

    fn open(&self, flags: i32, mode: u32) -> Option<Answer> {
        // A program outside may make or remove the file between the look and the opening.
        for _ in 0..16 {
            match self.open_once(flags, mode) {
                Some(Answer::Done(Err(libc::EEXIST))) if flags & libc::O_EXCL == 0 => {}
                Some(Answer::Done(Err(libc::ENOENT))) if flags & libc::O_CREAT != 0 => {}
                answer => return answer,
            }
        }
        None
    }

    fn open_once(&self, flags: i32, mode: u32) -> Option<Answer> {
        let known = libc::O_ACCMODE
            | libc::O_CREAT
            | libc::O_EXCL
            | libc::O_TRUNC
            | libc::O_APPEND
            | libc::O_NONBLOCK
            | libc::O_SYNC
            | libc::O_NOCTTY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | LARGEFILE;
        if flags & !known != 0 {
            return None;
        }
        let cloexec = flags & libc::O_CLOEXEC != 0;
        let kept = flags & (libc::O_ACCMODE | libc::O_APPEND | libc::O_NONBLOCK | libc::O_SYNC);
        let kept = kept | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_CLOEXEC;
        let open = |flags: i32| {
            // SAFETY: a valid C string; the descriptor is new and owned here.
            unsafe {
                let fd = libc::openat(self.folder.as_raw_fd(), self.name.as_ptr(), flags, 0o600);
                if fd < 0 { Err(errno()) } else { Ok(OwnedFd::from_raw_fd(fd)) }
            }
        };
        let Some(meta) = self.stat() else {
            if flags & libc::O_CREAT == 0 {
                return None;
            }
            return Some(match open(kept | libc::O_CREAT | libc::O_EXCL) {
                Ok(file) => {
                    // SAFETY: an open file.
                    unsafe { libc::fchmod(file.as_raw_fd(), (mode & 0o777) as libc::mode_t) };
                    Answer::File(file, cloexec)
                }
                Err(e) => Answer::Done(Err(e)),
            });
        };
        // A file with a second name may be a protected one by that.
        let plain = |meta: &libc::stat| meta.st_mode & libc::S_IFMT == libc::S_IFREG && meta.st_nlink == 1;
        let reads = flags & libc::O_ACCMODE == libc::O_RDONLY && flags & libc::O_TRUNC == 0;
        if !plain(&meta) || reads || flags & (libc::O_CREAT | libc::O_EXCL) == libc::O_CREAT | libc::O_EXCL {
            return None;
        }
        let file = match open(kept) {
            Ok(file) => file,
            Err(e) => return Some(Answer::Done(Err(e))),
        };
        // SAFETY: a zeroed structure that the call fills, and an open file.
        unsafe {
            let mut now: libc::stat = std::mem::zeroed();
            if libc::fstat(file.as_raw_fd(), &mut now) != 0 {
                return None;
            }
            // Without a name: removed since the look. The call alone could have got it like that too,
            // and no protected place has it.
            let removed = now.st_mode & libc::S_IFMT == libc::S_IFREG && now.st_nlink == 0;
            if !plain(&now) && !removed {
                return None;
            }
            if flags & libc::O_TRUNC != 0 && libc::ftruncate(file.as_raw_fd(), 0) != 0 {
                return Some(Answer::Done(Err(errno())));
            }
        }
        Some(Answer::File(file, cloexec))
    }

    fn remove(&self) -> Result<(), i32> {
        // SAFETY: a valid C string.
        let r = unsafe { libc::unlinkat(self.folder.as_raw_fd(), self.name.as_ptr(), 0) };
        if r == 0 { Ok(()) } else { Err(errno()) }
    }

    fn rename(&self, to: &At, flags: u32) -> Result<(), i32> {
        // SAFETY: valid C strings.
        let r = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                self.folder.as_raw_fd(),
                self.name.as_ptr(),
                to.folder.as_raw_fd(),
                to.name.as_ptr(),
                flags,
            )
        };
        if r == 0 { Ok(()) } else { Err(errno()) }
    }
}

/// The text at `address` in process `pid`.
fn text_of(pid: u32, address: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < PATH_MAX {
        let from = address.checked_add(out.len() as u64)?;
        // Up to the end of a page: the next may not be there.
        let mut part = vec![0u8; 4096 - (from % 4096) as usize];
        let ours = libc::iovec { iov_base: part.as_mut_ptr().cast(), iov_len: part.len() };
        let theirs = libc::iovec { iov_base: from as usize as *mut libc::c_void, iov_len: part.len() };
        // SAFETY: our part is as long as said; the kernel checks the other one.
        let got = unsafe { libc::process_vm_readv(pid as libc::pid_t, &ours, 1, &theirs, 1, 0) };
        let got = usize::try_from(got).ok().filter(|n| *n > 0)?;
        part.truncate(got);
        if let Some(end) = part.iter().position(|c| *c == 0) {
            out.extend_from_slice(&part[..end]);
            return (out.len() < PATH_MAX).then_some(out);
        }
        out.extend(part);
    }
    None
}

fn umask(pid: u32) -> Option<u32> {
    let status = std::fs::read(format!("/proc/{pid}/status")).ok()?;
    let status = String::from_utf8_lossy(&status);
    let line = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
    u32::from_str_radix(line.trim(), 8).ok()
}

/// Makes the folders that Cargo and the Node package managers would make directly in the project,
/// where `cmd` runs one of them there and it is not made yet. Git shows no empty folder.
pub(super) fn make_build_folders(cmd: &Command, kept: &Kept) {
    let script: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
    let words: HashSet<&str> =
        script.iter().flat_map(|a| a.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))).collect();
    let any = |of: &[&str]| of.iter().any(|w| words.contains(w));
    let cargo = any(&["cargo"])
        && any(&["build", "b", "check", "c", "test", "t", "run", "r", "clippy", "bench", "doc", "rustc", "nextest"]);
    let node = any(&["yarn"]) || any(&["npm", "pnpm", "bun"]) && any(&["install", "i", "ci", "add", "update"]);
    for root in &kept.roots {
        for (runs, manifest, folder) in [(cargo, "Cargo.toml", "target"), (node, "package.json", "node_modules")] {
            let path = root.join(folder);
            if !runs || path.exists() || kept.absent.contains(&path) || !root.join(manifest).is_file() {
                continue;
            }
            if folder == "node_modules" || !builds_elsewhere(root) {
                // What it cannot make the command cannot either.
                let _ = std::fs::create_dir(path);
            }
        }
    }
}

/// Whether Cargo is told to put its output in another folder than `target`.
fn builds_elsewhere(root: &Path) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cargo")));
    let folders = root.ancestors().map(|f| f.join(".cargo")).chain(home);
    let mut files = folders.flat_map(|f| ["config.toml", "config"].map(|name| f.join(name)));
    set("CARGO_TARGET_DIR")
        || set("CARGO_BUILD_TARGET_DIR")
        || files.any(|f| {
            let text = std::fs::read_to_string(f).unwrap_or_default();
            text.lines().any(|l| l.trim_start().starts_with("target-dir") || l.contains("build.target-dir"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_names_are_refused_in_every_spelling() {
        let refused = HashSet::from([plain(OsStr::new("Tools")), plain(OsStr::new("team.gitconfig"))]);
        for name in [
            ".git",
            ".GIT",
            "GIT~1",
            ".git.",
            ".g\u{200c}it",
            ".vscode",
            ".VSCode",
            ".v\u{17f}code",
            ".hus\u{212a}y",
            ".envrc ",
            ".envrc:x",
            "HEAD",
            "head",
            "objects",
            "refs",
            "commondir",
            "tools",
            "TOOLS",
            "team.gitconfig",
            "team.gitcon\u{fb01}g",
            "ENVRC~1",
            ".mcp.json",
            ".claude",
            ".cargo",
        ] {
            assert!(!may_change(&refused, OsStr::new(name)), "{name:?}");
        }
        for name in ["package-lock.json", "sedAb12Cd", "Cargo.lock", ".gitignore", "a b", "\u{e4}.txt", "notes~"] {
            assert!(may_change(&refused, OsStr::new(name)), "{name:?}");
        }
    }

    #[test]
    fn a_folder_that_got_the_number_of_a_deleted_one_is_not_taken_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().canonicalize().unwrap().join("project");
        std::fs::create_dir(&project).unwrap();
        let closed = folders(&Kept { roots: vec![project.clone()], ..Kept::default() });
        let (device, inode, made) = number(&project.metadata().unwrap());
        assert!(closed.contains_key(&(device, inode, made)));
        std::thread::sleep(std::time::Duration::from_millis(20));
        let later = dir.path().join("later");
        std::fs::create_dir(&later).unwrap();
        // When a number is given again is up to the file system, so it is put in here.
        let (_, _, made) = number(&later.metadata().unwrap());
        assert!(!closed.contains_key(&(device, inode, made)));
    }

    #[test]
    fn the_structures_are_those_of_the_kernel() {
        assert_eq!((size_of::<Notif>(), size_of::<Resp>(), size_of::<AddFd>()), (80, 24, 24));
    }
}
