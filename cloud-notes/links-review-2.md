# Fable, cloud: #209 native/links-and-agents at 91e8223b (2026-12-23)

Run on Linux. The PR's own tests pass there.

**Verdict: merge after finding 1.** No blocker. Astra's list: review-links-209-astra.md. Paths below
`bins/claude-switch/src` unless given in full.

1. SHOULD FIX. A subagent cut off by a crash blocks "Continue in another folder…" on the open tab for good.
   `crates/agent/src/subagents.rs:497-508`, `native_chat_tab.rs:4532`, `:4548-4560`. Reopened state Stopped with
   `ended_ms: None`, which the folder move takes for "still running". Fix: test the state (Waiting, Running, Asking)
   as `native_chat_tab/work.rs:150` does. PROVED for the data; the refusal by reading.
2. MINOR. Every streamed piece rechecks the disk for up to 32 other items. `view/model/memory_files.rs:45`,
   `view/model/file_refs.rs:116-131`. On its own thread. Fix: that recheck only for `Command::Poll`. PROVED, measured.
3. MINOR. Undo then redo loses the Task row's link until the chat is reopened. `crates/agent/src/subagents.rs:574-593`,
   `session.rs:1688`. Fix: run restore again on redo. PROVED.
4. MINOR. A resumed subagent changes its earlier row's title and state, and undoing the resume unlinks that row.
   `subagents.rs:510-524`, `view/ui/rows/compact.rs:83-91`. Fix: the title from the row's own record. PROVED (data).
5. MINOR. No count when only a worker runs and the turn is over. `view/opencode/mod.rs:1589-1638`, `view/ui.rs:1134`.
   Fix: show the working line, or correct the changelog. PROVED.
6. MINOR. A waiting subagent opens an empty page. `native_chat.rs:3315-3320`, `subagents.rs:409-414`. Fix: one line,
   "Waiting for a place". SUSPECTED.
7. MINOR, file format. An unknown state word drops the whole record. `crates/agent/src/history.rs:2081-2084`,
   `subagents.rs:113-124`. Fix: read an unknown state as ended; cheap now, awkward later. SUSPECTED.

Sound: links run through the Claude chat's own code with the same grants; no native-only way to open a program, a
network path, a parent folder or a junction; older versions skip the record; Claude and OpenCode tabs unchanged.

## For the parity plan (native/full-rows, native/one-decoder)

- Carries over: the native-child record and agent side (restore, openable, past, list, `Session::subagent_calls`),
  the working-line button, the list if the pane stays, `memory_files.rs` only if the open tab keeps an in-memory model.
- Thrown away: the lines in `compact.rs`, the `Shown.subagent` mapping and rename in `native_chat.rs`, probably
  `past_child`.
- The record's shape is right, launch mark plus call id. The decoder must: read
  `native.metadata.operations.background.launch` and add it to the link map now keyed by tool id alone
  (`crates/core/src/transcript.rs:864-870`); repeat restore's rule (a record whose launch is gone removes the child's
  records; a staged undo is not in the file); treat "no end record" as stopped, never running.
- In the Anthropic format the Task call can stand only in `native.content` with `message.content` empty
  (`crates/agent/src/history.rs:1788-1795`): a decoder reading only `message.content` misses it.

Not run on Windows; `open_local_file`, junction checks and the drawing of links inside rows not read.
