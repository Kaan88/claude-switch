//! A Windows npm shim runs through cmd.exe. Its immediate Node/Claude child owns the session.
//! On Linux the tab's process is Claude Code itself (`claude`, or `node` for an npm install):
//! there is no shim, and the list is read from `/proc`.

#[derive(Default)]
pub struct Processes(Vec<Process>);

/// A process list read off the window's thread (the running poll's worker), with when it was
/// read. Walking `/proc` opens a file per process: with thousands of them (a large build), on a
/// loaded machine, it took the window seconds. The window decides on the last one it was given,
/// as far as its age allows ([`Snapshot::after`], [`Snapshot::fresh`]).
pub struct Snapshot {
    pub processes: Processes,
    /// When the reading began: everything it lists ran at some moment after this.
    pub taken: std::time::Instant,
    /// The same moment in ms since 1970, to compare with a tab's start (`Term::started_ms`).
    pub taken_ms: i64,
}

/// How old a process list may be for a running tab's wrapped process (the npm shim's child on
/// Windows) to be read from it: two polls.
pub const FRESH: std::time::Duration = std::time::Duration::from_secs(10);

impl Snapshot {
    /// Reads the process list now. Not for the window's thread on Linux (see [`Snapshot`]).
    pub fn now() -> Self {
        let taken = std::time::Instant::now();
        let taken_ms = claude_switch_core::usage::now_ms() as i64;
        Self { processes: Processes::current(), taken, taken_ms }
    }

    /// Read whole, and begun after `moment`: what it says of a process holds for after then.
    pub fn after(&self, moment: std::time::Instant) -> bool {
        self.processes.read() && self.taken > moment
    }

    /// Read whole, begun after `started_ms` (ms since 1970), and no older than [`FRESH`].
    pub fn fresh(&self, started_ms: i64, now: std::time::Instant) -> bool {
        self.processes.read() && self.taken_ms > started_ms && now.saturating_duration_since(self.taken) <= FRESH
    }
}

/// How far a tab's process may have started from the tab's own start (100 ns units: a minute).
const START_SLACK: u64 = 60 * 10_000_000;

/// A Unix time in milliseconds as Windows' process times count (100 ns since 1601).
pub fn filetime(unix_ms: i64) -> u64 {
    (unix_ms.max(0) as u64 + 11_644_473_600_000) * 10_000
}

/// When the process `pid` was started (100 ns since 1601), if it can be read.
pub fn started(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        crate::tab_memory::win::started(pid)
    }
    #[cfg(unix)]
    {
        use claude_switch_core::procfs;
        let stat = procfs::stat(pid).ok().filter(|s| !s.ended())?;
        procfs::started_ms(&stat).map(|ms| filetime(i64::try_from(ms).unwrap_or(i64::MAX)))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = pid;
        None
    }
}

/// The programs that wrap a Claude Code (the npm shim) and those that are one.
#[cfg(windows)]
const WRAPPERS: &[&str] = &["cmd.exe"];
#[cfg(windows)]
const CLAUDES: &[&str] = &["claude.exe", "node.exe"];
#[cfg(not(windows))]
const WRAPPERS: &[&str] = &[];
#[cfg(not(windows))]
const CLAUDES: &[&str] = &["claude", "node"];

/// Whether a tab's Claude Code can run under a wrapper ([`Processes::wraps`]): then a running
/// tab's identity needs the process list.
pub const WRAPS: bool = !WRAPPERS.is_empty();

fn is_one_of(image: &str, names: &[&str]) -> bool {
    names.iter().any(|name| image.eq_ignore_ascii_case(name))
}

struct Process {
    pid: u32,
    parent: u32,
    image: String,
    /// When it started (100 ns since 1601), when the list says (Linux reads it with the rest).
    born: Option<u64>,
    /// Unix: its start as the system counts it (`procfs::Stat::start_ticks`), which a step of
    /// the wall clock does not move.
    #[cfg_attr(not(unix), allow(dead_code))]
    start: Option<u64>,
}

#[cfg(test)]
thread_local! {
    /// Tests: this many of the next snapshots fail.
    pub(crate) static SNAPSHOT_FAILS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: how many process lists this thread has read.
    pub(crate) static LISTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
impl Snapshot {
    /// Tests: a list of `(pid, parent, image)` as read at `taken`.
    pub(crate) fn of(list: &[(u32, u32, &str)], taken: std::time::Instant) -> Self {
        let processes = list
            .iter()
            .map(|&(pid, parent, image)| Process { pid, parent, image: image.into(), born: None, start: None })
            .collect();
        Self { processes: Processes(processes), taken, taken_ms: claude_switch_core::usage::now_ms() as i64 }
    }
}

impl Processes {
    /// Whether the list was read: a system always runs processes, so an empty one is a snapshot
    /// that failed, which says nothing about any process.
    pub fn read(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn wraps(&self, parent: u32, pid: u32) -> bool {
        self.0.iter().any(|p| p.pid == parent && is_one_of(&p.image, WRAPPERS))
            && self.0.iter().any(|p| p.pid == pid && p.parent == parent && is_one_of(&p.image, CLAUDES))
    }

    /// The Claude Codes `parent` started (the npm shim's child, when `parent` is the shim).
    pub fn children(&self, parent: u32) -> impl Iterator<Item = u32> + '_ {
        self.0.iter().filter(move |p| p.parent == parent && is_one_of(&p.image, CLAUDES)).map(|p| p.pid)
    }

    /// The process is still there, is a Claude Code (or the npm shim's cmd that wraps one), and
    /// was started near `expected` (100 ns since 1601, as `born` gives it): an id Windows has
    /// given to a newer process is not it. A start time that cannot be read is not held against it.
    /// On Unix a process found to fit the tab once keeps fitting it (`procfs::Accepted`): Linux
    /// reads start times in wall-clock time, so a step of the clock moves them all.
    pub fn claude_alive(&self, pid: u32, expected: u64, born: impl Fn(u32) -> Option<u64>) -> bool {
        let Some(found) =
            self.0.iter().find(|p| p.pid == pid && (is_one_of(&p.image, CLAUDES) || is_one_of(&p.image, WRAPPERS)))
        else {
            return false;
        };
        let fits = || born(pid).map(|at| at.abs_diff(expected) <= START_SLACK);
        #[cfg(unix)]
        if let Some(start) = found.start {
            static ACCEPTED: std::sync::LazyLock<claude_switch_core::procfs::Accepted<(u32, u64)>> =
                std::sync::LazyLock::new(Default::default);
            return ACCEPTED.check((pid, expected), (pid, start), fits) != Some(false);
        }
        let _ = found;
        fits() != Some(false)
    }

    /// When `pid` started (100 ns since 1601): as the list read it where it holds start times
    /// (Unix), else asked of the system now ([`started`]: one process opened, on Windows).
    pub fn started(&self, pid: u32) -> Option<u64> {
        match self.0.iter().find(|p| p.pid == pid) {
            Some(Process { born: Some(at), .. }) => Some(*at),
            _ if cfg!(unix) => None,
            _ => started(pid),
        }
    }

    /// The process's parent id and image name, for the identity log.
    pub fn describe(&self, pid: u32) -> Option<(u32, &str)> {
        self.0.iter().find(|p| p.pid == pid).map(|p| (p.parent, p.image.as_str()))
    }

    /// `root` and every process started under it, parents before children (`tab_memory`). A
    /// parent id Windows has given to a newer process can make an older, unrelated process look
    /// like a child: `started` (a process's creation time, when it can be read) leaves out a
    /// child that is older than its parent.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn tree(&self, root: u32, started: impl Fn(u32) -> Option<u64>) -> Vec<u32> {
        if root == 0 || !self.0.iter().any(|p| p.pid == root) {
            return Vec::new();
        }
        let mut tree = vec![root];
        let mut next = 0;
        while let Some(&parent) = tree.get(next) {
            next += 1;
            let born = started(parent);
            for p in &self.0 {
                // The cheap tests first: `started` opens the process (review F44).
                if p.parent != parent || tree.contains(&p.pid) {
                    continue;
                }
                let older = born.is_some_and(|born| started(p.pid).is_some_and(|child| child < born));
                if !older {
                    tree.push(p.pid);
                }
            }
        }
        tree
    }

    /// Every process `/proc` lists now that has not ended, by its command name.
    #[cfg(unix)]
    pub fn current() -> Self {
        #[cfg(test)]
        LISTS_READ.with(|n| n.set(n.get() + 1));
        #[cfg(test)]
        if SNAPSHOT_FAILS.with(|n| n.get().checked_sub(1).inspect(|left| n.set(*left)).is_some()) {
            return Self::default();
        }
        use claude_switch_core::procfs;
        let Ok(all) = procfs::all() else { return Self::default() };
        Self(
            all.into_iter()
                .filter(|s| !s.ended())
                .map(|s| {
                    let born = procfs::started_ms(&s).map(|ms| filetime(i64::try_from(ms).unwrap_or(i64::MAX)));
                    Process { pid: s.pid, parent: s.parent, image: s.name, born, start: Some(s.start_ticks) }
                })
                .collect(),
        )
    }

    #[cfg(not(any(windows, unix)))]
    pub fn current() -> Self {
        Self::default()
    }

    #[cfg(windows)]
    pub fn current() -> Self {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        };

        #[cfg(test)]
        LISTS_READ.with(|n| n.set(n.get() + 1));
        #[cfg(test)]
        if SNAPSHOT_FAILS.with(|n| n.get().checked_sub(1).inspect(|left| n.set(*left)).is_some()) {
            return Self::default();
        }
        // The snapshot can fail while processes start and end under it (ERROR_BAD_LENGTH, "retry
        // until it succeeds"): a few tries before the list is given up as unread.
        let mut snapshot = INVALID_HANDLE_VALUE;
        for _ in 0..5 {
            // SAFETY: TH32CS_SNAPPROCESS ignores the second argument and returns a snapshot handle.
            snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snapshot != INVALID_HANDLE_VALUE {
                break;
            }
        }
        if snapshot == INVALID_HANDLE_VALUE {
            return Self::default();
        }
        let mut p = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        // SAFETY: snapshot is valid; p is initialized and the size describes its writable fields.
        let mut ok = unsafe { Process32FirstW(snapshot, &mut p) };
        let mut entries = Vec::new();
        while ok != 0 {
            let end = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
            entries.push(Process {
                pid: p.th32ProcessID,
                parent: p.th32ParentProcessID,
                image: String::from_utf16_lossy(&p.szExeFile[..end]),
                born: None,
                start: None,
            });
            // SAFETY: the snapshot is still open and p remains initialized and writable.
            ok = unsafe { Process32NextW(snapshot, &mut p) };
        }
        // SAFETY: this handle is owned by this call and is closed exactly once.
        unsafe { CloseHandle(snapshot) };
        Self(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn only_the_immediate_claude_or_node_child_of_the_shim_can_match() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into(), born: None, start: None };
        let all =
            Processes(vec![p(10, 1, "cmd.exe"), p(11, 10, "node.exe"), p(12, 11, "claude.exe"), p(13, 10, "foo.exe")]);
        assert!(all.wraps(10, 11));
        assert!(!all.wraps(10, 12));
        assert!(!all.wraps(10, 13));
        assert!(!all.wraps(11, 12));
    }

    #[cfg(windows)]
    #[test]
    fn a_lost_terminals_process_counts_only_while_it_is_a_claude_code() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into(), born: None, start: None };
        let all = Processes(vec![p(10, 1, "claude.exe"), p(11, 1, "CMD.EXE"), p(12, 1, "notepad.exe")]);
        let tab = filetime(1_764_000_000_000);
        let unknown = |_| None;
        assert!(all.claude_alive(10, tab, unknown) && all.claude_alive(11, tab, unknown));
        assert!(!all.claude_alive(12, tab, unknown), "its id given to another program");
        assert!(!all.claude_alive(13, tab, unknown), "gone");
        assert!(all.claude_alive(10, tab, |_| Some(tab + 2 * 10_000_000)), "started with the tab");
        assert!(!all.claude_alive(10, tab, |_| Some(tab + 3600 * 10_000_000)), "a newer claude.exe given the id");
        assert_eq!(filetime(0), 116_444_736_000_000_000);
        assert_eq!(all.describe(10), Some((1, "claude.exe")));
    }

    #[test]
    fn a_tree_holds_every_descendant_and_nothing_older_than_its_parent() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into(), born: None, start: None };
        let all = Processes(vec![
            p(1, 0, "explorer.exe"),
            p(10, 1, "cmd.exe"),
            p(11, 10, "node.exe"),
            p(12, 11, "node.exe"),
            p(13, 11, "bash.exe"),
            p(14, 13, "sleep.exe"),
            p(20, 1, "other.exe"),
            // Its parent was an earlier process 11 that ended; the id went to the node above.
            p(30, 11, "stale.exe"),
        ]);
        let born = |pid: u32| Some(if pid == 30 { 5 } else { u64::from(pid) * 10 });
        assert_eq!(all.tree(10, born), [10, 11, 12, 13, 14]);
        assert_eq!(all.tree(10, |_| None), [10, 11, 12, 13, 30, 14], "unknown times are not held against it");
        assert!(all.tree(99, born).is_empty(), "a process that is gone has no tree");
        assert!(all.tree(0, born).is_empty());
        // Only a parent's children are opened, not every process once per tree member (F44).
        let opened = std::cell::Cell::new(0);
        let counted = |pid| {
            opened.set(opened.get() + 1);
            born(pid)
        };
        all.tree(10, counted);
        assert!(opened.get() <= 10, "{} opens for a tree of five", opened.get());
    }

    #[cfg(unix)]
    #[test]
    fn on_linux_claude_code_is_the_tabs_own_process_with_no_shim() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into(), born: None, start: None };
        let all = Processes(vec![p(10, 1, "claude"), p(11, 1, "node"), p(12, 1, "bash"), p(13, 12, "claude")]);
        let tab = filetime(1_764_000_000_000);
        let unknown = |_| None;
        assert!(all.claude_alive(10, tab, unknown) && all.claude_alive(11, tab, unknown));
        assert!(!all.claude_alive(12, tab, unknown), "a shell is not a Claude Code");
        assert!(!all.wraps(12, 13), "nor does it wrap one");
        assert!(!all.claude_alive(10, tab, |_| Some(tab + 3600 * 10_000_000)), "a newer claude given the id");
    }

    /// Linux reads start times in wall-clock time: after NTP steps the clock, the tab's own
    /// Claude Code reads as started an hour off. It is the same process (same start ticks).
    #[cfg(unix)]
    #[test]
    fn a_lost_terminals_claude_code_that_fit_once_keeps_fitting_after_a_clock_step() {
        let p = |pid, start| Process { pid, parent: 1, image: "claude".into(), born: None, start: Some(start) };
        let tab = filetime(1_764_000_123_456);
        let stepped = |_| Some(tab + 3600 * 10_000_000);
        let before = Processes(vec![p(40, 777)]);
        assert!(!before.claude_alive(40, tab, stepped), "never seen to fit: the time decides");
        assert!(before.claude_alive(40, tab, |_| Some(tab + 10_000_000)));
        assert!(before.claude_alive(40, tab, stepped), "the same process, after the step");
        let reused = Processes(vec![p(40, 999)]);
        assert!(!reused.claude_alive(40, tab, stepped), "a newer claude given the id");
    }

    #[cfg(unix)]
    #[test]
    fn on_linux_the_list_and_start_times_come_from_proc() {
        use std::time::{Duration, Instant};
        // `sh` starts `sleep` under it and waits: a tree of two.
        let mut child = std::process::Command::new("sh").args(["-c", "sleep 30; true"]).spawn().unwrap();
        let root = child.id();
        let deadline = Instant::now() + Duration::from_secs(5);
        let tree = loop {
            let tree = Processes::current().tree(root, started);
            // The shell forks and then execs `sleep`: wait until the child is `sleep`, not the
            // shell's own copy between the two (seen on macOS).
            let all = Processes::current();
            if tree.len() >= 2 && all.read() && all.describe(tree[1]).is_some_and(|(_, image)| image == "sleep") {
                break tree;
            }
            assert!(Instant::now() < deadline, "sleep did not start under sh");
            std::thread::sleep(Duration::from_millis(10));
        };
        let all = Processes::current();
        assert!(all.read());
        // macOS's /bin/sh starts the shell it is set to (bash by default) in its own place.
        let described = all.describe(root);
        if cfg!(target_os = "macos") {
            assert!(
                matches!(described, Some((parent, "sh" | "bash" | "dash" | "zsh")) if parent == std::process::id())
            );
        } else {
            assert_eq!(described, Some((std::process::id(), "sh")));
        }
        assert_eq!(
            all.describe(tree[1]).map(|(parent, image)| (parent, image.to_owned())),
            Some((root, "sleep".into()))
        );
        let now = filetime(claude_switch_core::usage::now_ms() as i64);
        let born = started(root).unwrap();
        assert!(born.abs_diff(now) < 5 * 10_000_000, "started about now");
        assert!(started(tree[1]).unwrap() >= born, "the child is no older than its parent");
        child.kill().unwrap();
        child.wait().unwrap();
        let _ = std::process::Command::new("kill").arg(tree[1].to_string()).status();
        assert_eq!(started(root), None, "gone");
        assert!(Processes::current().describe(root).is_none());
        SNAPSHOT_FAILS.with(|n| n.set(1));
        assert!(!Processes::current().read(), "a list that could not be read says so");
        assert!(Processes::current().read());
    }
}
