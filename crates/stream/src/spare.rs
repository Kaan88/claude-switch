//! What a hung stream tab's end may take with it (docs/JSON-MODE.md, "Ending, sleep and wake":
//! "Switch ends Claude Code's process and then the job's remaining processes that have no window.
//! It never ends one with a window"). The rule is decided here from a list of processes taken at
//! one moment, so it can be tested without starting any; `child::job` takes the list.
//!
//! A process is ended only when every one of these holds, else it is spared (when unsure, a
//! program is left running rather than ended):
//!
//! - It is in the tab's job, and is not a console host (`conhost.exe`, `OpenConsole.exe`: they
//!   end with the last program on their console).
//! - Its program is a console program (the image's subsystem is the console's): a shell, node,
//!   Python, git, a tool Claude Code runs. A windowed program (a browser and its helpers, an
//!   editor, an Electron app, an app under test) is never ended, even before its window is up.
//! - Every process between it and Claude Code is one of the job's console programs too, so it
//!   is Claude Code's own descendant and not something started by a program that is spared. A
//!   chain cut where a parent exited (`cmd /c start /b node server.js`, `bash -c "node srv.js
//!   &"`: the shell is gone, its server stays) counts as Claude Code's: the job holds nothing
//!   but Claude Code and what it and its descendants started, and the rest of the rule (a
//!   console program, on Claude Code's console or a hidden one, nothing with a window at or
//!   below it) still holds for it.
//! - Its console is Claude Code's or one made inside the tab's tree with no window (a tool's
//!   hidden console). A console in a window of its own (`start cmd /k`, a classic console window,
//!   or one Windows Terminal hosts, whose window belongs to `WindowsTerminal.exe` outside the job)
//!   is a program with a window.
//! - Nothing below it is a windowed program, owns a visible window, or has a console of its own
//!   in a window: a tree that holds a window is spared whole.

use std::collections::{HashMap, HashSet};

/// One process as the list saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    /// The image file's name, as the list gives it (`node.exe`).
    pub name: String,
    /// Its image is a console program (subsystem 3). `false` when it could not be read.
    pub console_program: bool,
    /// The process hosting its console (`conhost.exe`, `OpenConsole.exe`); `None` without one or
    /// when it could not be read.
    pub console_host: Option<u32>,
}

fn is_console_host(name: &str) -> bool {
    name.eq_ignore_ascii_case("conhost.exe") || name.eq_ignore_ascii_case("openconsole.exe")
}

/// The pids of `job` (Claude Code's, `claude`, already ended) that may be ended, by the rules
/// above. `procs` is every process at one moment; `windowed` the pids that own a visible window,
/// listed after `procs` was taken.
pub fn to_end(claude: u32, procs: &[Proc], job: &HashSet<u32>, windowed: &HashSet<u32>) -> Vec<u32> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        if p.parent != p.pid {
            children.entry(p.parent).or_default().push(p);
        }
    }
    // Claude Code and everything below it, by the list's parent links.
    let mut tree: HashSet<u32> = HashSet::from([claude]);
    let mut todo = vec![claude];
    while let Some(pid) = todo.pop() {
        for c in children.get(&pid).into_iter().flatten() {
            if tree.insert(c.pid) {
                todo.push(c.pid);
            }
        }
    }
    // A console with no window, made by Claude Code or below it (or in the job).
    let quiet_console = |host: Option<u32>| {
        host.is_some_and(|h| (tree.contains(&h) || job.contains(&h)) && h != 0 && !windowed.contains(&h))
    };
    // May this process be ended as far as it alone goes?
    let plain = |p: &Proc| {
        p.console_program && !is_console_host(&p.name) && !windowed.contains(&p.pid) && quiet_console(p.console_host)
    };
    // Is the whole tree below `p` free of windows and windowed programs?
    let below_is_plain = |p: &Proc| {
        let mut seen = HashSet::from([p.pid]);
        let mut todo = vec![p.pid];
        while let Some(pid) = todo.pop() {
            for c in children.get(&pid).into_iter().flatten() {
                if !seen.insert(c.pid) {
                    continue;
                }
                // A console host below it ends with its programs; its window still counts.
                let ok = if is_console_host(&c.name) { !windowed.contains(&c.pid) } else { plain(c) };
                if !ok {
                    return false;
                }
                todo.push(c.pid);
            }
        }
        true
    };
    // Is every process between `p` and Claude Code one of the job's plain console programs, up
    // to Claude Code or to a parent that exited? A parent that is gone (its pid not listed, or
    // reused by a process outside the job) cuts the chain; a parent still there that is spared
    // (a windowed program, one on a console in a window) spares what it started.
    let from_claude = |p: &Proc| {
        let mut at = p.parent;
        let mut steps = 0;
        loop {
            if at == claude {
                return true;
            }
            steps += 1;
            if steps >= 64 {
                return false;
            }
            match by_pid.get(&at) {
                None => return true,
                Some(a) if !job.contains(&a.pid) => return true,
                Some(a) if plain(a) => at = a.parent,
                Some(_) => return false,
            }
        }
    };
    let mut out: Vec<u32> = procs
        .iter()
        .filter(|p| p.pid != claude && job.contains(&p.pid))
        .filter(|p| plain(p) && from_claude(p) && below_is_plain(p))
        .map(|p| p.pid)
        .collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE: u32 = 100;
    const HOST: u32 = 101;

    fn proc(pid: u32, parent: u32, name: &str, console_program: bool, console_host: Option<u32>) -> Proc {
        Proc { pid, parent, name: name.into(), console_program, console_host }
    }

    /// Claude Code (ended), its own console's host, and `rest`.
    fn list(rest: &[Proc]) -> Vec<Proc> {
        let mut v = vec![proc(HOST, CLAUDE, "conhost.exe", true, None)];
        v.extend_from_slice(rest);
        v
    }

    fn job(procs: &[Proc]) -> HashSet<u32> {
        procs.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn claude_codes_own_shells_and_servers_with_no_window_are_ended() {
        let procs = list(&[
            proc(200, CLAUDE, "bash.exe", true, Some(HOST)),
            proc(201, 200, "sleep.exe", true, Some(HOST)),
            proc(300, CLAUDE, "node.exe", true, Some(HOST)),
            // A tool's hidden console: its host is in the tree and has no window.
            proc(400, CLAUDE, "pwsh.exe", true, Some(401)),
            proc(401, 400, "conhost.exe", true, None),
        ]);
        assert_eq!(to_end(CLAUDE, &procs, &job(&procs), &HashSet::new()), [200, 201, 300, 400]);
    }

    #[test]
    fn a_windowed_program_is_spared_with_everything_above_it_even_before_its_window_is_up() {
        // `npm start` of an Electron app, and a browser's helper with no window of its own.
        let procs = list(&[
            proc(200, CLAUDE, "bash.exe", true, Some(HOST)),
            proc(201, 200, "node.exe", true, Some(HOST)),
            proc(202, 201, "electron.exe", false, None),
            proc(300, CLAUDE, "cmd.exe", true, Some(HOST)),
            proc(301, 300, "chrome.exe", false, None),
            proc(302, 301, "chrome.exe", false, None),
        ]);
        assert!(to_end(CLAUDE, &procs, &job(&procs), &HashSet::new()).is_empty());
    }

    #[test]
    fn a_console_in_a_window_of_its_own_is_spared() {
        let procs = list(&[
            proc(200, CLAUDE, "bash.exe", true, Some(HOST)),
            // `start cmd /k` under Windows Terminal: its host is WindowsTerminal's, outside.
            proc(201, 200, "cmd.exe", true, Some(900)),
            proc(300, CLAUDE, "cmd.exe", true, Some(HOST)),
            // `start cmd /k` in a classic console window: its host owns the visible window.
            proc(301, 300, "cmd.exe", true, Some(302)),
            proc(302, 301, "conhost.exe", true, None),
            proc(900, 1, "OpenConsole.exe", true, None),
        ]);
        let job: HashSet<u32> = [HOST, 200, 201, 300, 301, 302].into();
        let windowed: HashSet<u32> = [302].into();
        assert!(to_end(CLAUDE, &procs, &job, &windowed).is_empty(), "both spared, and the shells that started them");
    }

    #[test]
    fn a_tree_that_owns_a_window_is_spared_and_a_sibling_without_one_is_not() {
        let procs = list(&[
            proc(200, CLAUDE, "python.exe", true, Some(HOST)),
            proc(201, 200, "python.exe", true, Some(HOST)),
            proc(300, CLAUDE, "node.exe", true, Some(HOST)),
        ]);
        let windowed: HashSet<u32> = [201].into();
        assert_eq!(to_end(CLAUDE, &procs, &job(&procs), &windowed), [300]);
    }

    #[test]
    fn only_claude_codes_own_descendants_in_the_job_and_never_a_console_host() {
        let procs = list(&[
            // In the job but started by a spared program.
            proc(200, CLAUDE, "explorer.exe", false, None),
            proc(201, 200, "cmd.exe", true, Some(HOST)),
            // A console program outside the job is not the tab's.
            proc(400, CLAUDE, "node.exe", true, Some(HOST)),
            // A program whose image or console could not be read.
            proc(500, CLAUDE, "x.exe", false, Some(HOST)),
            proc(501, CLAUDE, "node.exe", true, None),
        ]);
        let job: HashSet<u32> = [HOST, 200, 201, 500, 501].into();
        assert!(to_end(CLAUDE, &procs, &job, &HashSet::new()).is_empty());
    }

    #[test]
    fn a_windowless_orphan_whose_shell_exited_is_ended_and_one_with_a_window_is_spared() {
        let procs = list(&[
            // `cmd /c start /b node server.js`: cmd exited; node, and what it started, stay.
            proc(300, 77, "node.exe", true, Some(HOST)),
            proc(301, 300, "node.exe", true, Some(HOST)),
            // `bash -c "node srv.js &"`: bash exited and its pid went to a program outside.
            proc(400, 900, "node.exe", true, Some(HOST)),
            proc(900, 1, "notepad.exe", false, None),
            // A hidden console of its own, made in the tab's tree.
            proc(450, 78, "python.exe", true, Some(451)),
            proc(451, 450, "conhost.exe", true, None),
            // Spared: one with a windowed program below it, one on a console in a window of its
            // own, one on Windows Terminal's console, one with a visible window.
            proc(500, 79, "python.exe", true, Some(HOST)),
            proc(501, 500, "electron.exe", false, None),
            proc(600, 80, "cmd.exe", true, Some(601)),
            proc(601, 600, "conhost.exe", true, None),
            proc(700, 81, "cmd.exe", true, Some(950)),
            proc(950, 1, "OpenConsole.exe", true, None),
            proc(800, 82, "node.exe", true, Some(HOST)),
        ]);
        let job: HashSet<u32> = [HOST, 300, 301, 400, 450, 451, 500, 501, 600, 601, 700, 800].into();
        let windowed: HashSet<u32> = [601, 800].into();
        assert_eq!(to_end(CLAUDE, &procs, &job, &windowed), [300, 301, 400, 450]);
    }
}
