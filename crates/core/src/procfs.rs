//! Unix: what the system says of a process, in the place of ToolHelp snapshots and process
//! handles (`running`, `bridge::process`, and the app's tab identity). Linux reads `/proc`;
//! macOS, which has none, asks libproc (`proc_listallpids`, `proc_pidinfo`).
//!
//! A pid read here can be given to another process as soon as the one read ends; each caller
//! checks what it read against a start time ([`started_ms`]) or holds the process otherwise.

use std::io;

/// What the system says of one process (Linux: `/proc/<pid>/stat`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub pid: u32,
    /// Its command name (the program's file name: at most 15 bytes on Linux, 31 on macOS).
    pub name: String,
    /// `R`, `S`, `D`, `T`, `Z` and so on (macOS's states are given the same letters).
    pub state: char,
    pub parent: u32,
    pub group: u32,
    /// When it started: Linux, in clock ticks since boot; macOS, in microseconds since 1970.
    /// Read it through [`started_ms`].
    pub start_ticks: u64,
}

impl Stat {
    /// It has ended: a zombie waiting for its parent, or on its way out.
    pub fn ended(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

#[cfg(target_os = "linux")]
/// The process `pid` from `/proc/<pid>/stat`. `NotFound` once it is gone (also when it ends
/// while being read, which gives `ESRCH`).
pub fn stat(pid: u32) -> io::Result<Stat> {
    if pid == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let text = std::fs::read(format!("/proc/{pid}/stat"))
        .map_err(|e| if e.raw_os_error() == Some(libc::ESRCH) { io::ErrorKind::NotFound.into() } else { e })?;
    // The kernel cuts a name at 15 bytes, which can split a character: read it lossily.
    parse(pid, &String::from_utf8_lossy(&text))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("/proc/{pid}/stat")))
}

#[cfg(target_os = "linux")]
/// The fields of a `stat` line. The name is read up to the last `)`: it may hold spaces and
/// parentheses of its own.
fn parse(pid: u32, text: &str) -> Option<Stat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?.to_owned();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    Some(Stat {
        pid,
        name,
        state: rest.first()?.chars().next()?,
        parent: rest.get(1)?.parse().ok()?,
        group: rest.get(2)?.parse().ok()?,
        start_ticks: rest.get(19)?.parse().ok()?,
    })
}

#[cfg(target_os = "linux")]
/// Every pid in `/proc` now. An error when `/proc` cannot be read.
pub fn pids() -> io::Result<Vec<u32>> {
    Ok(std::fs::read_dir("/proc")?.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).collect())
}

/// Every process now that can be read (one that ends while the list is read is left out).
pub fn all() -> io::Result<Vec<Stat>> {
    Ok(pids()?.into_iter().filter_map(|pid| stat(pid).ok()).collect())
}

#[cfg(target_os = "linux")]
/// The clock ticks a second (`sysconf(_SC_CLK_TCK)`, 100 on every Linux in use).
fn ticks_per_second() -> u64 {
    // SAFETY: sysconf takes a plain value and returns a number or -1.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(hz).ok().filter(|&hz| hz > 0).unwrap_or(100)
}

#[cfg(target_os = "linux")]
/// When the system started, in seconds since 1970 (`btime` in `/proc/stat`). Whole seconds, cut
/// short: a time made from it is up to a second early.
///
/// Kept for [`BOOT_KEPT`]: `/proc/stat` holds a line per CPU and per interrupt, and was read for
/// every start time, many times a poll. The boot moment does not change, but the kernel gives it
/// in wall-clock time, which moves when the clock is set (NTP's first sync after boot): read
/// again now and then, so such a step is followed within a minute.
fn boot_seconds() -> Option<u64> {
    use std::sync::Mutex;
    use std::time::Instant;
    static KEPT: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, secs)) = *kept
        && at.elapsed() < BOOT_KEPT
    {
        return Some(secs);
    }
    let secs = read_boot_seconds()?;
    *kept = Some((Instant::now(), secs));
    Some(secs)
}

/// How long [`boot_seconds`] keeps what it read.
#[cfg(target_os = "linux")]
const BOOT_KEPT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "linux")]
fn read_boot_seconds() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    text.lines().find_map(|line| line.strip_prefix("btime ")).and_then(|s| s.trim().parse().ok())
}

#[cfg(target_os = "linux")]
/// When the process `stat` describes started, in ms since 1970. Up to a second early (the boot
/// time is kept in whole seconds), never late; the order of two processes' starts is exact to a
/// clock tick.
pub fn started_ms(stat: &Stat) -> Option<u64> {
    let hz = ticks_per_second();
    Some(boot_seconds()? * 1000 + stat.start_ticks.checked_mul(1000)? / hz)
}

/// Processes once found to fit a time they were checked against, by what they were checked for
/// (`K`: a record's path, a tab), each with the process that fit: its pid and start
/// (`start_ticks`, which does not move with the clock). On Linux a start time is made from the
/// boot time, which the kernel gives in wall-clock time: when NTP steps the clock forward, a
/// process that started before a record it wrote reads as started after it. A process that fit
/// once keeps fitting while it runs; a newer process given the same pid has another start.
pub struct Accepted<K>(std::sync::Mutex<std::collections::HashMap<K, (u32, u64)>>);

impl<K> Default for Accepted<K> {
    fn default() -> Self {
        Self(std::sync::Mutex::new(std::collections::HashMap::new()))
    }
}

impl<K: Eq + std::hash::Hash> Accepted<K> {
    /// Whether process `(pid, start_ticks)` fits `key`: yes when it fit before, else what `fits`
    /// says now, remembered when yes. `None` (it could not be told) is neither remembered nor
    /// held against it; a no forgets the process that fit before.
    pub fn check(&self, key: K, process: (u32, u64), fits: impl FnOnce() -> Option<bool>) -> Option<bool> {
        if self.lock().get(&key) == Some(&process) {
            return Some(true);
        }
        let fit = fits();
        match fit {
            Some(true) => {
                self.lock().insert(key, process);
            }
            Some(false) => {
                self.lock().remove(&key);
            }
            None => {}
        }
        fit
    }

    /// Forgets what fit `key` (its process has ended).
    pub fn forget(&self, key: &K) {
        self.lock().remove(key);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<K, (u32, u64)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(target_os = "linux")]
/// The real and effective user ids of `pid` (`Uid:` in `/proc/<pid>/status`).
pub fn users(pid: u32) -> Option<(u32, u32)> {
    let text = String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/status")).ok()?).into_owned();
    let mut ids = text.lines().find_map(|line| line.strip_prefix("Uid:"))?.split_whitespace();
    Some((ids.next()?.parse().ok()?, ids.next()?.parse().ok()?))
}

/// macOS: the process `pid` from libproc. `NotFound` once it is gone; a zombie is still read
/// (`Z`), as `/proc` lists one.
#[cfg(target_os = "macos")]
pub fn stat(pid: u32) -> io::Result<Stat> {
    let info = bsd_info(pid)?;
    // The longer name when there is one: `pbi_comm` is cut at 16 bytes, `pbi_name` at 32.
    let name = if info.pbi_name[0] != 0 { c_name(&info.pbi_name) } else { c_name(&info.pbi_comm) };
    let state = match info.pbi_status {
        libc::SIDL => 'I',
        libc::SRUN => 'R',
        libc::SSLEEP => 'S',
        libc::SSTOP => 'T',
        libc::SZOMB => 'Z',
        _ => '?',
    };
    let start = info.pbi_start_tvsec.saturating_mul(1_000_000).saturating_add(info.pbi_start_tvusec);
    Ok(Stat { pid, name, state, parent: info.pbi_ppid, group: info.pbi_pgid, start_ticks: start })
}

/// macOS: `PROC_PIDTBSDINFO` for `pid`.
#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> io::Result<libc::proc_bsdinfo> {
    let raw = libc::c_int::try_from(pid).ok().filter(|&p| p > 0).ok_or(io::ErrorKind::NotFound)?;
    // SAFETY: proc_bsdinfo is plain data; all zeroes is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // A non-zero `arg` asks for a zombie too: with 0 the kernel looks among live processes only,
    // and an ended, unreaped child read as gone.
    // SAFETY: `info` is writable for `size` bytes until the call returns.
    let n = unsafe { libc::proc_pidinfo(raw, libc::PROC_PIDTBSDINFO, 1, (&raw mut info).cast(), size) };
    if n == size {
        return Ok(info);
    }
    let e = io::Error::last_os_error();
    // A pid that is not there gives ESRCH; one of another user's that cannot be read, EPERM.
    Err(match e.raw_os_error() {
        Some(libc::ESRCH) | Some(0) | None => io::ErrorKind::NotFound.into(),
        _ => e,
    })
}

#[cfg(target_os = "macos")]
fn c_name(raw: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = raw.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// macOS: every pid now (`proc_listallpids`). An error when the list cannot be read, or cannot be
/// read whole: a caller that checks a list against what it holds must not take a short one for
/// the whole.
#[cfg(target_os = "macos")]
pub fn pids() -> io::Result<Vec<u32>> {
    // SAFETY: with no buffer the call returns how many pids there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // libproc gives 0 on failure.
    if count <= 0 {
        return Err(io::Error::other("the process list cannot be read"));
    }
    // Room for those started between the two calls.
    let mut buf = vec![0 as libc::c_int; count as usize + 64];
    for _ in 0..PID_LIST_TRIES {
        let bytes = libc::c_int::try_from(buf.len() * std::mem::size_of::<libc::c_int>()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `buf` is writable for `bytes` bytes until the call returns.
        let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
        match listed(n, buf.len()) {
            Listed::Whole(n) => {
                buf.truncate(n);
                return Ok(buf.into_iter().filter_map(|pid| u32::try_from(pid).ok().filter(|&p| p > 0)).collect());
            }
            Listed::Grow => buf.resize(buf.len() * 2, 0),
            Listed::Failed => return Err(io::Error::other("the process list cannot be read")),
        }
    }
    Err(io::Error::other("the process list cannot be read whole"))
}

/// How many times [`pids`] doubles its buffer for a list that keeps filling it before it gives up.
#[cfg(target_os = "macos")]
const PID_LIST_TRIES: u32 = 8;

/// What one `proc_listallpids` call into a buffer of `len` pids gave.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq, Eq)]
enum Listed {
    /// The first `n` slots hold the whole list.
    Whole(usize),
    /// The call filled the buffer, so the list may have been cut short: ask again with more room.
    Grow,
    /// The call failed (libproc gives a count, and 0 on failure: there is always a process).
    Failed,
}

#[cfg(any(target_os = "macos", test))]
fn listed(n: i32, len: usize) -> Listed {
    match usize::try_from(n) {
        Ok(0) | Err(_) => Listed::Failed,
        Ok(n) if n < len => Listed::Whole(n),
        Ok(_) => Listed::Grow,
    }
}

/// macOS: when the process `stat` describes started, in ms since 1970 (the kernel keeps it to the
/// microsecond).
#[cfg(target_os = "macos")]
pub fn started_ms(stat: &Stat) -> Option<u64> {
    (stat.start_ticks > 0).then_some(stat.start_ticks / 1000)
}

/// macOS: the real and effective user ids of `pid`.
#[cfg(target_os = "macos")]
pub fn users(pid: u32) -> Option<(u32, u32)> {
    let info = bsd_info(pid).ok()?;
    Some((info.pbi_ruid, info.pbi_uid))
}

/// The program file `pid` runs (Linux: its `exe` link, without the " (deleted)" a file replaced
/// while it runs reads with). An error for another user's process and for one that has ended.
#[cfg(target_os = "linux")]
pub fn exe(pid: u32) -> io::Result<std::path::PathBuf> {
    let image = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    let text = image.to_string_lossy();
    Ok(text.strip_suffix(" (deleted)").map_or(image.clone(), std::path::PathBuf::from))
}

/// macOS: the program file `pid` runs (`proc_pidpath`). An error for another user's process and
/// for one that has ended.
#[cfg(target_os = "macos")]
pub fn exe(pid: u32) -> io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let raw = libc::c_int::try_from(pid).ok().filter(|&p| p > 0).ok_or(io::ErrorKind::NotFound)?;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for its length until the call returns.
    let n = unsafe { libc::proc_pidpath(raw, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pid_list_that_fills_its_buffer_is_asked_again() {
        assert_eq!(listed(10, 74), Listed::Whole(10));
        assert_eq!(listed(73, 74), Listed::Whole(73));
        assert_eq!(listed(74, 74), Listed::Grow);
        // A count past the buffer is never a whole list either.
        assert_eq!(listed(80, 74), Listed::Grow);
        assert_eq!(listed(0, 74), Listed::Failed);
        assert_eq!(listed(-1, 74), Listed::Failed);
    }

    #[test]
    fn a_process_that_fit_once_keeps_fitting_after_a_clock_step() {
        let accepted = Accepted::default();
        assert_eq!(accepted.check("a", (7, 100), || Some(false)), Some(false), "never fit: asked");
        assert_eq!(accepted.check("a", (7, 100), || None), None, "could not be told: not remembered");
        assert_eq!(accepted.check("a", (7, 100), || Some(false)), Some(false));
        assert_eq!(accepted.check("a", (7, 100), || Some(true)), Some(true));
        // The clock stepped: its start time now reads as later. It is the same process.
        assert_eq!(accepted.check("a", (7, 100), || Some(false)), Some(true));
        assert_eq!(accepted.check("a", (7, 100), || unreachable!()), Some(true), "not asked again");
        // A newer process given pid 7 has another start, and is asked.
        assert_eq!(accepted.check("a", (7, 900), || Some(false)), Some(false));
        assert_eq!(accepted.check("a", (7, 100), || Some(false)), Some(false), "a no forgets the old one");
        assert_eq!(accepted.check("b", (8, 5), || Some(true)), Some(true));
        assert_eq!(accepted.check("a", (8, 5), || Some(false)), Some(false), "kept for what it fit only");
        accepted.forget(&"b");
        assert_eq!(accepted.check("b", (8, 5), || Some(false)), Some(false), "forgotten once it ended");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_with_spaces_and_parentheses_is_read_whole() {
        let line = "42 (a (b) c) S 7 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        let s = parse(42, line).unwrap();
        assert_eq!((s.name.as_str(), s.state, s.parent, s.group, s.start_ticks), ("a (b) c", 'S', 7, 42, 12345));
        assert!(parse(42, "42 (x) S 7").is_none(), "a short line is not read");
        let cut = b"42 (aaaaaaaaaaaaaa\xc3) S 7 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 9 0 0";
        assert_eq!(parse(42, &String::from_utf8_lossy(cut)).unwrap().parent, 7, "a name cut inside a character");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_boot_time_is_kept_and_matches_proc_stat() {
        let read = read_boot_seconds().unwrap();
        assert_eq!(boot_seconds(), Some(read));
        // Kept: a second call reads nothing (it gives the same value however often it is asked).
        assert_eq!(boot_seconds(), Some(read));
        let me = stat(std::process::id()).unwrap();
        assert_eq!(started_ms(&me), started_ms(&me));
    }

    #[test]
    fn this_process_and_a_child_read_as_they_are() {
        let me = stat(std::process::id()).unwrap();
        assert!(!me.ended() && me.parent != 0);
        assert_eq!(users(me.pid), {
            // SAFETY: plain calls without arguments.
            Some(unsafe { (libc::getuid(), libc::geteuid()) })
        });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let kid = stat(child.id()).unwrap();
        assert_eq!(kid.parent, me.pid);
        let at = started_ms(&kid).unwrap();
        assert!(at <= now + 2_000 && at + 2_000 >= now, "started about now: {at} vs {now}");
        assert!(started_ms(&me).unwrap() <= at);
        assert!(all().unwrap().iter().any(|s| s.pid == kid.pid));
        child.kill().unwrap();
        // Ended and not yet reaped: still listed, as a zombie.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stat(kid.pid).unwrap().ended() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.wait().unwrap();
        assert_eq!(stat(kid.pid).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(stat(0).unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
