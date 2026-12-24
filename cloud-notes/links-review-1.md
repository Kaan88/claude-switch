# PR 209 — independent review

Reviewed `91e8223b` against merge base `38d4a4bc`, including implementation commit `51c69638`, the surrounding code, relevant history, `AGENTS.md` and `docs/NATIVE-AGENT.md`.

**I would hold the merge.** I found two blockers, eight issues worth fixing and two minor issues. The planned replacement of compact rows will leave most of them in place.

“Proved” below means established from the code. “Suspected” means the outcome depends on timing or runtime conditions. I made no changes and ran no builds or tests.

Paths beginning with `view/` and `native_chat` are relative to `bins/claude-switch/src/`. Agent paths are relative to `crates/agent/src/`.

## BLOCKER

### 1. Undo can leave an outside file actionable after its permission has gone

**Proved ordering defect. Timing-dependent user impact.**

`view/model.rs:786–789, 839–854, 1187–1196`  
`view/model/memory_files.rs:19–50`  
`view/ui/input.rs:343–348`

- An answer names a file outside the working folder. A successful Write grants permission to preview it.
- Undo the turn containing that Write while retaining the earlier answer.
- The model removes the Write immediately, but the previous `NamedFile` remains available until the background thread processes the removal.
- Click the earlier answer during that interval. The viewer accepts the old permission. A slow file check can make the interval substantial.

`files_view` protects against switching conversations. It does not protect against changes within the same conversation. The click-time disk check establishes that the file exists, without checking whether the current transcript still grants access.

**Smallest fix:** Invalidate affected grants synchronously when a successful Write/Edit disappears or changes. Associate asynchronous results with the relevant revision so an older result cannot restore them.

**Tests:** `native_work.rs:179–211` waits until the permission disappears. It would pass with this defect. Hold the resolver, remove the Write, and attempt the click before releasing the resolver.

### 2. Clicking a link can still hang the window thread

**Proved synchronous I/O. Suspected duration of the hang.**

`view/ui/input.rs:343–347`  
`view/links.rs:95–115, 238–239`  
`run.rs:395–403`  
`shell_open.rs:197–209, 225–236`

A local drive responds when the link is discovered, then becomes slow or unavailable. The user clicks a folder, a non-Markdown document, or Ctrl-clicks a Markdown file.

The window thread performs `local_folder`, `open_local_file`, and potentially another `is_dir` or `is_file` before the shell operation is queued. Explorer itself runs asynchronously, but these filesystem calls can stall the entire window.

This is inherited from Claude chat and newly exposed in native tabs.

**Smallest fix:** Move the complete external-open operation, including filesystem revalidation, onto the existing shell worker infrastructure. Keep the final checks immediately before dispatch. Report failures through the existing failure queue.

**Tests:** The new tests exercise Markdown preview and focus refresh. They do not exercise delayed external-open validation or measure whether pointer release returns promptly.

## SHOULD FIX

### 3. Redo restores the Task text but loses its subagent link

**Proved.**

`subagents.rs:574–592`  
`session.rs:1675–1683, 1697–1706`  
`native_chat.rs:2016–2022`

Complete a Task, undo its prompt, then redo it. `discard_from` removes the child and its call records. Redo restores the conversation and files without restoring those records.

The Task becomes an ordinary tool row and its child disappears from the Agents panel. Closing and reopening can bring the link back.

**Smallest fix:** Retain discarded records separately while undo is staged. On redo, restore them as read-only historical children and emit `Event::Children`. Drop them when undo becomes final.

**Tests:** `tests/subagents.rs:1590–1635` covers staged undo and committing it, but never redo. The older redo test checks files.

### 4. A stopped historical child can permanently block “Continue in another folder”

**Proved.**

`subagents.rs:503–505`  
`native_chat_tab.rs:4519–4559`

Reopen a session interrupted while a child was running. Restoration correctly assigns `ChildState::Stopped`, but leaves `ended_ms` empty.

The folder-change guard treats every child without an end timestamp as running. It therefore refuses the move even though the restored child cannot run or be resumed. Waiting or reopening does not resolve this.

**Smallest fix:** Use `session.has_active_children()` in the guard.

**Tests:** `tests/subagents.rs:1555–1587` already constructs precisely this interrupted session. Extend the folder-change integration test with that fixture.

### 5. The button disappears when only a background worker remains

**Proved.**

`view/opencode/mod.rs:1589–1639`  
`view/ui.rs:682–688`

Start a background worker, let the parent finish its answer, and leave the worker running.

The count includes workers, but the idle working-line branch checks only active children. With no children, it clears the footer. The count consequently has nowhere to draw.

**Smallest fix:** Include live workers in the native idle-footer condition and choose wording appropriate to the remaining work.

**Tests:** `native_work.rs:309–384` injects workers while two children and the parent are running. A worker-only idle case is missing.

### 6. The open list continues to advertise finished work as running

**Proved.**

`view/opencode/mod.rs:515–518, 630–640, 2501–2544`

Open the list and leave it displayed while a child or worker finishes. Its label and state remain frozen. A new job does not appear. Selecting an ended entry still opens it because the selection handler checks existence rather than activity.

The stable IDs correctly prevent one entry from silently becoming another. The stale state is the problem.

**Smallest fix:** Refresh the menu when the underlying panel snapshot changes, preserving the selected ID. Alternatively, mark ended entries and disable them. Recheck activity when choosing.

**Tests:** The current test finishes the children after closing the menu. It would miss this.

### 7. Some keyboard and text routes bypass the open list

**Proved.**

`view/opencode/mod.rs:1008–1025, 3450–3478, 3641–3697, 3700–3731, 4323–4334`  
`opencode_chat_tab.rs:1172–1218`

Ordinary key events are correctly intercepted. However, the separate text, paste, picture-paste and keyboard context-menu routes do not check `conv_menu`.

For example, opening the list and invoking the keyboard context-menu command can open the composer's edit menu above it. A macOS IME commit can also reach the draft.

**Smallest fix:** Give the open conversation menu ownership of these routes and treat it as an overlay in `current_ime_surface`.

**Tests:** The new test checks Escape and mouse selection. It does not assert that the draft, selection and composer menu remain unchanged across these input routes.

### 8. Streaming repeats file detection and disk checks

**Proved.**

`view/model.rs:1174–1178`  
`view/model/memory_files.rs:19–45`  
`view/model/file_refs.rs:41, 79–100, 116–127`  
`view/preview.rs:209–213`

Each streamed update clones the growing item and sends it to an unbounded channel. Whenever the worker catches up, the next piece reparses the whole answer, checks its names again, and refreshes up to 32 older items.

`try_iter()` coalesces an existing backlog. It does nothing for pieces arriving individually. A slow disk also allows a backlog of complete answer copies to accumulate.

**Smallest fix:** Defer link extraction for streaming answers until completion, or debounce it with a bounded latest-item queue. Separate periodic refresh from item updates.

**Tests:** No new test counts parsing, resolver calls or queued bytes over a streamed answer.

### 9. Ordinary Read and Edit paths still have no clickable surface

**Proved.**

`native_chat.rs:3745–3755`  
`view/ui/rows.rs:1241–1265, 1277–1328, 1500–1503`  
`view/ui/paint.rs:108–134, 613–616`

Read an existing Markdown file whose contents do not repeat its filename. The resolver knows the file. The visible header is an expand/collapse action, while its expanded body contains only the result.

Successful Write/Edit rows similarly draw the path as a header and the diff without file links. Compact rendering also skips the full renderer's end-of-turn file chips.

The new test proves that a folder **inside Read output** is clickable. It does not prove that the Read's own displayed path is clickable.

**Smallest fix:** Give the displayed path its own action or expose the resolved file in the expanded detail. Implement this in the shared rows so it survives the migration.

**Tests:** Click the actual Read, Write and Edit filenames in fixtures where the output never repeats them.

### 10. Historical Task records can silently disappear on save failure

**Proved.**

`session.rs:1456–1464`  
`subagents.rs:791–795, 820–827`  
`history.rs:1455–1457`

The save callback discards every error from `file.child(record)`.

If the final record cannot be written, a completed child can reopen as stopped. If both records fail while the child's own file succeeds, the parent loses the association completely. There is no retry or warning.

**Smallest fix:** Preserve failed records in the history's pending-write mechanism, retry them before closing or transferring the writer, and report persistent failure.

**Tests:** Use the existing simulated write-failure facility to fail the start and end records independently, then reopen.

## MINOR

### 11. Resuming a child rewrites the appearance of earlier Task rows

**Proved. Compact-only presentation fault.**

`view/ui/rows/compact.rs:72–94`  
`subagents.rs:495–505`

Start a child with description “Find callers”, then resume it with “Check documentation”. Both Task rows display the latest child's title and state. The first row can even appear to have failed because the later resume failed.

Both correctly open the same conversation.

**Smallest fix:** Use each Task's own summary and completed result state for its historical row. Use the child snapshot for navigation and current activity.

**Tests:** `native_work.rs:255–283` checks the chosen ID and conversation, without checking the original row's label.

### 12. The new record shape is missing from the redactor's reserved words

**Proved. Unusual configuration.**

`redact.rs:164–168, 355–357, 444–460`  
`history.rs:132, 1508–1516`  
`subagents.rs:138–150`

The repository already fixed this exact class of problem for `native-cost` in commit `3cddfeda`.

A configured key matching `native-child` or `started_ms` can be accepted and then mask the record's type or required field name. Restoration silently ignores the resulting record.

**Smallest fix:** Reserve the new structural strings, following `3cddfeda`, and extend its record-shape test.

## Other checks

| Area | Review result |
|---|---|
| Programs, network paths, parent hops and junctions | Native uses the existing Claude resolver and document allowlist. I found no separate native bypass. |
| Misleading Markdown labels | Native inherits Claude's explicit Markdown destination behavior. A descriptive label can differ from its destination. The new tests do not verify what the user sees before clicking. |
| Changed paths | Markdown preview reopens through the checked local-file reader. External opening still has a timing gap between validation and asynchronous shell dispatch. I did not establish a native-specific bypass. |
| Relative paths | The normal opening, model replacement and folder-move constructors pass the selected tab folder. Child views reuse that folder and reset their link scope. |
| Parallel Tasks and reused IDs | Matching the launch mark plus call ID is sound. The new tests meaningfully exercise this. |
| Failed starts | Unknown agents and unknown resume IDs retain ordinary failed Task rows. |
| Older session formats | The separate `native-child` record type is a good compatibility choice. Older readers skip unknown record types. Files without these records remain readable without invented associations. |
| Integrity and compaction | Records pass through the normal history writer and digest accounting. I found no demonstrated corruption of the parent conversation. Malformed child payloads are silently ignored. |
| Escape and lost presses | Ordinary Escape closes the list without stopping the turn. The existing lost-press route clears the UI press. A held-button focus-loss test is still absent. |
| Narrow windows | The test covers 420-pixel-wide windows. The count falls back to a number below 320 pixels of body width. |
| OpenCode and Claude | Native enablement is gated appropriately. No demonstrated behavioral regression in either existing chat type. |

## What survives the full-row migration

**Keep**

- `memory_files.rs`, the model's file events and the existing Claude resolver, with the invalidation and streaming fixes.
- Child records, restoration, launch-mark matching and historical transcript reading.
- The working-line count, menu and worker navigation.
- The native session and end-to-end tests, adapting their row selectors.

**Discard or adapt**

- The three `m.files.get(...)` additions in `compact.rs`. Full rows already receive resolved files.
- The compact agent-row presentation and its latest-title problem.
- The dependency on `m.compact.is_some()` for native child navigation in `view/ui/input.rs:401–402`. Full rows already offer an agent transcript action, but native navigation must remain routed through `Command::ViewChild` after compact mode disappears.
- The compact-specific treatment of Task notifications.

The migration will not correct stale grants, synchronous click checks, lost redo associations, stopped-child folder blocking, or the worker and menu problems.

## Verdict

**Merge after fixes 1–10.** I would also take the small redactor fix now. Finding 11 can be handled during the imminent full-row migration.

The architecture is reusable. The two blockers concern behavior that will survive that migration, so deleting `compact.rs` is not a reason to defer them.