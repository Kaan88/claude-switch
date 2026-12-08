# Review prompt: whole-app review, area 9 — UI, UX and notifications

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 9 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-ui` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: what the owner sees and does: the dialogs and Settings, the session list and details, the new session picker, the top bar, the welcome screen, usage display and warnings, notifications, the tray and attention.** Is anything confusing, misleading, hard to reach by keyboard, or broken at some size, scale or theme? Can a notice be lost, doubled or wrong?

## In scope, ranked by risk

### P1
1. **Dialogs and Settings.** [dialogs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/dialogs.rs), [dialogs/settings/pages.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/dialogs/settings/pages.rs), [workers_page.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/workers_page.rs), [welcome.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/welcome.rs), [newsession.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/newsession.rs).
   - Also the other pages under `dialogs/settings/`.

   *Questions:*
   - Are destructive actions confirmed, and is the default button the safe one?
   - Can each dialog be used by keyboard alone, and does Escape always cancel?
   - Are errors worded so the owner knows what to do?

### P1
2. **The main window.** [list.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/list.rs), [details.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/details.rs), [topbar.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/topbar.rs), [app_draw.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/app_draw.rs), [windowlook.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/windowlook.rs), [usage_ui.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/usage_ui.rs).
   - It draws on the CPU, with scaling from the host.

   *Questions:*
   - What breaks at 100% / 200% scale, a tiny window, a very long name, right-to-left or CJK text, or a light theme?

### P0
3. **Notifications, tray and attention.** [attention.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/attention.rs), [usage_warnings.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/usage_warnings.rs), [tray.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/tray.rs), [tray_linux.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/tray_linux.rs), [tray_menu.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-ui/bins/claude-switch/src/tray_menu.rs).
   - On Wayland `request_user_attention` is never used (KWin grants it by focusing the window); an in-app toast stands in when neither a notice nor a flash can.

   *Questions:*
   - Can a "Waiting for you" or a usage warning be lost, repeated or shown for the wrong tab?
   - Can a notice steal focus or appear while the owner is typing?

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
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-ui.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
