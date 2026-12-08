# Review prompt: whole-app review, area 6 — sessions on disk: the list, search, marks, archive, delete and import

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`. It draws on the CPU (softbuffer), and its event loop sleeps until an event arrives or a timer is due.

**This is not a diff review.** It is area 6 of a whole-app review that goes one area at a time (area 1, credentials and accounts, is Kaan88/claude-switch#23). Review the code as it stands at branch `review/2026-12-08-sessions` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: reading Claude Code's transcripts and the desktop apps' records, the session list, search (full text and by meaning), app-owned marks, archive, delete and import.** Can Switch change or delete a transcript it shouldn't? Can a large or malformed transcript freeze or crash it? Can marks or names be lost or mixed between sessions?

## In scope, ranked by risk

### P0
1. **Deleting and archiving.** [delete.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/delete.rs), [delete.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/delete.rs), [archive.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/archive.rs), [archive.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/archive.rs), [archive_report.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/archive_report.rs).
   - Deletes go to the Recycle Bin / Trash. Archive never changes a transcript.

   *Questions:*
   - Can a delete take a folder or file that doesn't belong only to that session (a shared folder, a symlink, a session still running)?
   - Can a race with a running Claude Code, or another Switch window, delete the wrong thing?

### P0
2. **Reading transcripts.** [transcript.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/transcript.rs), [sessions.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/sessions.rs), [stats.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/stats.rs), [prompt_clean.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/prompt_clean.rs), [grouping.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/grouping.rs).
   - `transcript.rs` is the largest file in the app (incremental, read-only views).

   *Questions:*
   - Are all reads bounded in size and time? What does a 2 GB transcript, a 10 MB line, or invalid UTF-8 do?
   - Can the incremental reader mis-attribute lines after a file was rewritten or truncated?

### P1
3. **Marks, names and the list.** [marks.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/marks.rs), [merge.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/merge.rs), [session_marks.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/session_marks.rs), [list.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/list.rs), [session_panel.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/session_panel.rs), [naming.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/naming.rs), [recent_folders.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/recent_folders.rs).
   - A damaged marks file is never replaced with empty defaults. Two windows merge three-way.

   *Questions:*
   - Can a mark or name be lost when two windows save at once?
   - Does a title suggestion send anything beyond the chosen excerpts?

### P1
4. **Search and import.** [fulltext.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/fulltext.rs), [conversation_search.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/conversation_search.rs), [meaning.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/meaning.rs), [meaning.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/meaning.rs), [import.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/crates/core/src/import.rs), [import_dialog.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-sessions/bins/claude-switch/src/import_dialog.rs).
   - Search by meaning is opt-in and off by default. Import only reads the picked folder.

   *Questions:*
   - Can an imported folder's paths or symlinks make Switch read or write outside it?
   - Does search by meaning send anything off the machine without the owner's choice?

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
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-sessions.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_
