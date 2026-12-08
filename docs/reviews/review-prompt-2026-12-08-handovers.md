# Review prompt: whole-app review, area 4 — handovers, rollover, compaction, goals and the usage limit

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 4 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-handovers` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: moving a conversation on: handovers (in place and to a new session), rollover, Switch's own compaction, the summarizer it runs, goals, branching, and carrying on after the usage limit.** Can a handover lose the conversation, send it to the wrong place or run something unasked? Can it act on the wrong tab or session? Can an automatic step loop or fire twice?

## In scope, ranked by risk

### P0
1. **The automatic handover and rollover.** [auto_handover.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/auto_handover.rs), [handover_in_place.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/handover_in_place.rs), [rollover.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/crates/core/src/rollover.rs), [rollover_hook.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/rollover_hook.rs).
   - While on, Switch's tabs get `DISABLE_AUTO_COMPACT=1`; a watcher reads each tab's transcript tail off the UI thread and hands over at the threshold, by default in place (`/clear` in that tab).

   *Questions:*
   - Can `/clear` or the continuation be typed into the wrong tab, or while the owner is typing, or mid-turn?
   - Can it fire twice for one threshold, or never, after a restart, a sleep or a failed summary?
   - Is the hook command (exec form) safe against paths with spaces and quotes?

### P0
2. **Writing the handover.** [compact_dialog.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/compact_dialog.rs), [handover_jobs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/handover_jobs.rs), [handover_progress.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/handover_progress.rs), [compact_runner.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/compact_runner.rs), [compact_open.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/compact_open.rs), [compact_cli.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/compact_cli.rs), [compact.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/crates/core/src/compact.rs), [codex_open.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/bins/claude-switch/src/codex_open.rs).
   - The summarizer is Claude or OpenCode, with no shell and text only in arguments.

   *Questions:*
   - Can transcript text reach a command line, a shell or a file name?
   - Is the original deleted only after the new session is verified?
   - Is anything sent to a model the owner didn't choose?

### P1
3. **Goals, branches and the usage limit.** [goal.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/crates/core/src/goal.rs), [branch.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/crates/core/src/branch.rs), [limit.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-handovers/crates/core/src/limit.rs).

   *Questions:*
   - Can a goal reminder be sent to the wrong session, or repeat forever?
   - Can a branch cut write over the original transcript?
   - Is the limit's reset time parsed safely (time zones, a notice in another language)?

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
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-handovers.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
