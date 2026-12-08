//! Unix: what `/proc` says of a process, in the place of ToolHelp snapshots and process handles
//! (`running`, `bridge::process`, and the app's tab identity).
//!
//! A pid read here can be given to another process as soon as the one read ends; each caller
//! checks what it read against a start time ([`started_ms`]) or holds the process otherwise.

use std::io;

/// What `/proc/<pid>/stat` says of one process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub pid: u32,
    /// Its command name (`comm`: the program's file name, at most 15 bytes).
    pub name: String,
    /// `R`, `S`, `D`, `T`, `Z` and so on.
    pub state: char,
    pub parent: u32,
    pub group: u32,
    /// When it started, in clock ticks since boot.
    pub start_ticks: u64,
}

impl Stat {
    /// It has ended: a zombie waiting for its parent, or on its way out.
    pub fn ended(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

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

/// Every pid in `/proc` now. An error when `/proc` cannot be read.
pub fn pids() -> io::Result<Vec<u32>> {
    Ok(std::fs::read_dir("/proc")?.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).collect())
}

/// Every process now that can be read (one that ends while the list is read is left out).
pub fn all() -> io::Result<Vec<Stat>> {
    Ok(pids()?.into_iter().filter_map(|pid| stat(pid).ok()).collect())
}

/// The clock ticks a second (`sysconf(_SC_CLK_TCK)`, 100 on every Linux in use).
fn ticks_per_second() -> u64 {
    // SAFETY: sysconf takes a plain value and returns a number or -1.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(hz).ok().filter(|&hz| hz > 0).unwrap_or(100)
}

/// When the system started, in seconds since 1970 (`btime` in `/proc/stat`). Whole seconds, cut
/// short: a time made from it is up to a second early.
fn boot_seconds() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    text.lines().find_map(|line| line.strip_prefix("btime ")).and_then(|s| s.trim().parse().ok())
}

/// When the process `stat` describes started, in ms since 1970. Up to a second early (the boot
/// time is kept in whole seconds), never late; the order of two processes' starts is exact to a
/// clock tick.
pub fn started_ms(stat: &Stat) -> Option<u64> {
    let hz = ticks_per_second();
    Some(boot_seconds()? * 1000 + stat.start_ticks.checked_mul(1000)? / hz)
}

/// The real and effective user ids of `pid` (`Uid:` in `/proc/<pid>/status`).
pub fn users(pid: u32) -> Option<(u32, u32)> {
    let text = String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/status")).ok()?).into_owned();
    let mut ids = text.lines().find_map(|line| line.strip_prefix("Uid:"))?.split_whitespace();
    Some((ids.next()?.parse().ok()?, ids.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_spaces_and_parentheses_is_read_whole() {
        let line = "42 (a (b) c) S 7 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        let s = parse(42, line).unwrap();
        assert_eq!((s.name.as_str(), s.state, s.parent, s.group, s.start_ticks), ("a (b) c", 'S', 7, 42, 12345));
        assert!(parse(42, "42 (x) S 7").is_none(), "a short line is not read");
        let cut = b"42 (aaaaaaaaaaaaaa\xc3) S 7 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 9 0 0";
        assert_eq!(parse(42, &String::from_utf8_lossy(cut)).unwrap().parent, 7, "a name cut inside a character");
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
