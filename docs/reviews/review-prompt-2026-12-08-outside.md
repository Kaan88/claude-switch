# Review prompt: whole-app review, area 7 — updates and outside programs

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 7 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-outside` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: Switch's own update, the Claude Code update, the outside helpers (OpenCode, the workers bridge), MCP server edits, and the installers and release tooling.** Can an update install something that isn't genuine, or leave the app broken? Can an outside program's files or output make Switch run or write something? Is anything downloaded over a channel that can be tampered with?

## In scope, ranked by risk

### P0
1. **Switch's own update.** [switch_update.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/bins/claude-switch/src/switch_update.rs), [installer/claude-switch.iss](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/installer/claude-switch.iss), [installer/user-path.iss](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/installer/user-path.iss), [tools/write-switch-update.ps1](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/tools/write-switch-update.ps1), [.github/workflows/release.yml](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/.github/workflows/release.yml).
   - Background installation and a restart offer.

   *Questions:*
   - How is the download verified (signature, hash, pinned host)? Can a downgrade or a replay be forced?
   - Can a half-installed update leave the app unable to start? Is the installer's PATH edit safe?
   - Are the release workflow's permissions and secrets scoped tightly?

### P0
2. **The Claude Code update.** [cc_update.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/bins/claude-switch/src/cc_update.rs), [tools/cli-compat.ps1](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/tools/cli-compat.ps1), [tools/claude-code-withdrawn.txt](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/tools/claude-code-withdrawn.txt), [.github/workflows/cli-compat.yml](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/.github/workflows/cli-compat.yml), [.github/workflows/claude-code-withdrawn.yml](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/.github/workflows/claude-code-withdrawn.yml).
   - Claude Code is updated at Switch's start to the newest version the compatibility check passed.

   *Questions:*
   - Is the version list itself trusted, and how? Can a withdrawn version still be installed?
   - What happens to running tabs during the update?

### P1
3. **Helpers and MCP servers.** [helpers.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/helpers.rs), [helpers_offer.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/bins/claude-switch/src/helpers_offer.rs), [pieces.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/pieces.rs), [bridge.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/bridge.rs), [workers.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/workers.rs), [workers_tab.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/bins/claude-switch/src/workers_tab.rs), [mcp_edit.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/mcp_edit.rs), [mcp_servers.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/core/src/mcp_servers.rs), [lib.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-outside/crates/opencode/src/lib.rs).
   - MCP changes go through `claude mcp` with each account's folder.

   *Questions:*
   - Can the bridge's state folder or `workers.json` (written by another program) make Switch run something or read outside it?
   - Can an MCP server's name or command, typed by the owner, be misquoted when passed to `claude mcp`?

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
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-outside.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
