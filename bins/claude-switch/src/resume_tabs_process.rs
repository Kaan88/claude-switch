//! A Windows npm shim runs through cmd.exe. Its immediate Node/Claude child owns the session.

#[derive(Default)]
pub struct Processes(Vec<Process>);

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
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

struct Process {
    pid: u32,
    parent: u32,
    image: String,
}

#[cfg(test)]
thread_local! {
    /// Tests: this many of the next snapshots fail.
    pub(crate) static SNAPSHOT_FAILS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Processes {
    /// Whether the list was read: a system always runs processes, so an empty one is a snapshot
    /// that failed, which says nothing about any process.
    pub fn read(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn wraps(&self, parent: u32, pid: u32) -> bool {
        self.0.iter().any(|p| p.pid == parent && p.image.eq_ignore_ascii_case("cmd.exe"))
            && self.0.iter().any(|p| {
                p.pid == pid
                    && p.parent == parent
                    && (p.image.eq_ignore_ascii_case("node.exe") || p.image.eq_ignore_ascii_case("claude.exe"))
            })
    }

    /// The process is still there, is a Claude Code (or the npm shim's cmd that wraps one), and
    /// was started near `expected` (100 ns since 1601, as `born` gives it): an id Windows has
    /// given to a newer process is not it. A start time that cannot be read is not held against it.
    pub fn claude_alive(&self, pid: u32, expected: u64, born: impl Fn(u32) -> Option<u64>) -> bool {
        let claude = self.0.iter().any(|p| {
            p.pid == pid
                && ["claude.exe", "node.exe", "cmd.exe"].iter().any(|image| p.image.eq_ignore_ascii_case(image))
        });
        claude && born(pid).is_none_or(|at| at.abs_diff(expected) <= START_SLACK)
    }

    /// The process's parent id and image name, for the identity log.
    pub fn describe(&self, pid: u32) -> Option<(u32, &str)> {
        self.0.iter().find(|p| p.pid == pid).map(|p| (p.parent, p.image.as_str()))
    }

    /// `root` and every process started under it, parents before children (`tab_memory`). A
    /// parent id Windows has given to a newer process can make an older, unrelated process look
    /// like a child: `started` (a process's creation time, when it can be read) leaves out a
    /// child that is older than its parent.
    #[cfg_attr(not(windows), allow(dead_code))]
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

    #[cfg(not(windows))]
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

    #[test]
    fn only_the_immediate_claude_or_node_child_of_the_shim_can_match() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into() };
        let all =
            Processes(vec![p(10, 1, "cmd.exe"), p(11, 10, "node.exe"), p(12, 11, "claude.exe"), p(13, 10, "foo.exe")]);
        assert!(all.wraps(10, 11));
        assert!(!all.wraps(10, 12));
        assert!(!all.wraps(10, 13));
        assert!(!all.wraps(11, 12));
    }

    #[test]
    fn a_lost_terminals_process_counts_only_while_it_is_a_claude_code() {
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into() };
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
        let p = |pid, parent, image: &str| Process { pid, parent, image: image.into() };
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
}
