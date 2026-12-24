# Fable, cloud: Undo, Redo and Stop in native agent tabs (#202)

Commit read: 38d4a4bc (main). Shortened; run on Linux.

**Verdict: no BLOCKER.** The user's own edits before, between and after the agent's are kept in every
sequence traced. Five SHOULD FIX, six MINOR. The 48 existing undo tests pass.

## SHOULD FIX

1. **Undo and Redo do their file work on the window's thread.** `bins/claude-switch/src/native_chat.rs:1018`,
   `:2001`, `:2003`, `:3080`; the work is `crates/agent/src/undo.rs:467` and `:678`. A slow or unreachable
   drive, a held file or many files freeze every tab. `session.rs:1652` holds the session state throughout, so
   `is_running()` and `close()` wait too. Fix: run stage and redo on a thread, as ListSessions does at
   `native_chat.rs:1927`, and show `revert_busy` meanwhile. PROVED.
2. **The banner counts kept files as restored.** `view/opencode/composer.rs:3067`, `view/opencode/revert.rs:634`
   and `:649`, fed by `native_chat.rs:3587`. Banner, send card and redo card are all wrong when a file was kept;
   common with a formatter. Fix: count only files whose status is not "kept", add "N left as they are".
   PROVED for the banner's input; the three texts by reading.
3. **A background subagent can write just after Undo has put files back.** `session.rs:1660` stages before
   `:1665` stops the children; `tools/mod.rs:1194` checks only the child's own stop flag. The change stays,
   unlisted and not undoable. Fix: while an undo is staged, refuse `before_change` for the undone prompts
   (`undo.rs:402`). PROVED with the window widened to 1.5 s.
4. **A linked file becomes a plain file, and Undo does not bring the link back.** `tools/write.rs:158`,
   `undo.rs:408`. Fix: when the path itself is a link to a file, write to the resolved target and file the undo
   entry under it. PROVED on Linux for Edit and Write; Windows by reading.
5. **A saved copy is written back without a check.** `undo.rs:377` writes it without a sync or a sum; `:522` and
   `:686` read it back as it is. An empty or short copy replaces the user's file. Fix: length and hash in the log
   row and `staged.json`, keep the file when they differ, sync the copy. PROVED for the mechanism; that a power
   loss leaves such a copy is SUSPECTED.

## MINOR

- Windows retries every "access denied" for 2.75 s per file (`write.rs:167-193`), also for a read-only file. SUSPECTED.
- Redo recreates a made file with default rights (755 became 644); Undo leaves empty folders the turn made. PROVED.
  Replacing by rename drops owner, extended attributes, hard links; on Windows explicit ACLs, the hidden attribute
  and alternate streams. Read.
- Copies are never pruned until the session is deleted, old contents of files such as `.env` included. Read.
- A background command of an undone turn keeps running, and the notice does not say so (`tools/shells.rs:2219`). Read.
- Undo in a forked chat has no copies for prompts before the fork, and does not say so. Read.
- Linux and macOS: an unmounted share reads as "no file" (`undo.rs:852`). Read.

## Not read

`session/ledger.rs`, `tools/shells.rs` and `crates/core/src/secret*.rs` parts of #202; remote, headless job,
OpenCode undo, compaction, Windows sandbox; `revert.rs` drawing and keys after line 330.
