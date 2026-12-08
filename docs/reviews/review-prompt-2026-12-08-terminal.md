# Review prompt: whole-app review, area 3 — terminal tabs, input and saved tabs

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 3 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-terminal` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: the terminal tabs: the pseudo-terminal, keys and pastes, find, splits, the tab strip, and the saved tabs that come back after a restart or a crash.** Can typed or pasted text be lost, doubled, reordered or sent to the wrong tab? Can a terminal's output do something it shouldn't? Can saved tabs be lost or restored wrong?

## In scope, ranked by risk

### P0
1. **Keys, pastes and the terminal.** [term.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/term.rs), [termapp.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/termapp.rs), [termkeys.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/termkeys.rs), [typing.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/typing.rs), [fieldmouse.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/fieldmouse.rs).
   - A typed key's own path comes first (owner: "text input must be smooth, always").

   *Questions:*
   - Can a paste be split, reordered or sent to another tab or pane? Is bracketed paste honoured, and can pasted text escape it?
   - Can a program's output (escape sequences: OSC 52 clipboard, hyperlinks, title, window ops, huge lines) read or write the clipboard, open something, or freeze or crash the window?
   - Is any blocking work left on the key path?

### P1
2. **Find, splits and the tab strip.** [termfind.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/termfind.rs), [panes.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/panes.rs), [tabs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/tabs.rs), [tabcontrols.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/tabcontrols.rs), [termtheme.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/termtheme.rs).

   *Questions:*
   - Can find be slow enough to freeze the window on a large scrollback?
   - Do closing, moving and splitting tabs keep focus, input and process ownership right?

### P0
3. **Saved tabs.** [resume_tabs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs.rs), [resume_tabs_autosave.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs_autosave.rs), [resume_tabs_disk.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs_disk.rs), [resume_tabs_side.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs_side.rs), [resume_tabs_offer.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs_offer.rs), [resume_tabs_restart.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/resume_tabs_restart.rs), [save_queue.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-terminal/bins/claude-switch/src/save_queue.rs).
   - Only identifiers are saved, never commands, names or screen contents. Saves run on one writer thread.

   *Questions:*
   - Can a crash, a second window or a failed write lose the tabs, or bring back tabs from another window?
   - Can a damaged or hostile `terminal-tabs.json` make Switch run something?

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
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-terminal.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
