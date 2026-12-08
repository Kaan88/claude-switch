# Review prompt: whole-app review, area 2 — launching, processes and tab identity

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 2 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-processes` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: everything that starts, watches, identifies or ends a process: the `claude` CLI per account, OpenCode, the workers bridge, second Switch processes, and the tie between a terminal tab and the Claude Code session it runs.** Can Switch start the wrong program, with the wrong arguments or environment? Can it attach a tab to a session that isn't its own? Can it end, or fail to end, the wrong process tree? Can another local program make it do any of these?

## In scope, ranked by risk

### P0
1. **Starting a process.** [run.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/run.rs), [launch.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/crates/core/src/launch.rs), [cli_args.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/cli_args.rs), [main.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/main.rs).
   - `run.rs` is the one place that starts a process. `launch.rs` only returns a `Launch`.

   *Questions:*
   - Can a session id, folder path, account name or setting reach a command line unquoted, or through a shell (`cmd.exe`, `sh -c`, AppleScript, `open`)?
   - Which variables does a child inherit? Are Claude session or login variables from Switch's own parent stripped (`launch.rs` line ~37)?
   - Is the right `claude` found? Think about PATH order, a planted `claude.cmd` in the working folder on Windows, and the npm shim.

### P0
2. **Requests from a second Switch process.** [handover_pipe.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/handover_pipe.rs).
   - A second Claude Switch process may hand two requests to the running window: open a saved session, and hand over.

   *Questions:*
   - Can another user, or a non-Switch program of the same user, connect to the pipe or socket and make the window open or run something?
   - Are the pipe's name, its permissions and the request's parsing safe against long, malformed or replayed input?

### P0
3. **Which sessions are running, and which tab owns which.** [running.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/crates/core/src/running.rs), [procfs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/crates/core/src/procfs.rs), [resume_tabs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/resume_tabs.rs), [resume_tabs_process.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/resume_tabs_process.rs), [resume_tabs_ownership.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/resume_tabs_ownership.rs), [source.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/source.rs).
   - Recent change: identity is decided from a process snapshot taken off the window thread (`process::Snapshot`, `Look::{Wait, Now, Pids}`).

   *Questions:*
   - Can pid reuse, a stale snapshot, `/clear`, or the Windows npm shim make a tab take another session's id?
   - Are the `/proc` reads (Linux), `libproc` / `sysctl` (macOS) and ToolHelp (Windows) bounded and sound?

### P1
4. **Ending and sleeping processes.** [tab_memory.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/tab_memory.rs), [term.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/bins/claude-switch/src/term.rs), [process.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/crates/opencode/src/process.rs), [spare.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-processes/crates/stream/src/spare.rs).
   - Idle Claude tabs give their memory back; closing a tab ends its process tree.

   *Questions:*
   - Is the whole tree ended, and only that tree? Think about a child that changed its process group or session, and a pid that was reused.
   - Can a tab put to sleep lose typed input or a turn in progress?

## Review areas
- **Security:** injection, path traversal, TOCTOU, untrusted input, permissions of files Switch creates.
- **Correctness:** data loss, races, wrong target, failures on each OS.
- **Implementation:** structure, simpler alternatives, duplicated logic, maintainability.
- **UI design:** say NONE if nothing.
- **Usability:** error messages, confusing or surprising behaviour.

## Skip
- Anything outside this area. The other PRs in the series cover the rest.
- Findings already accepted in earlier reports: the listed-group pid race, macOS liveness failures shortening a listed group, TIFF bit depth beyond 16 bits per channel, no macOS test for `NO_EXCHANGE`, the daily retry after a bundle-exchange refusal, the macOS Keychain exit codes not checked natively.
- Formatting, naming, comment wording and style nits.

## Required deliverable
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-processes.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
