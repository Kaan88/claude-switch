# What to borrow from OpenCode, and the memory work

Two research passes on 2026-12-20, from docs, releases, issues and source only: neither app was run and nothing was
measured. Sizes in MB are estimates. "Missing in Switch" comes from reading our code at `c46a1f77`.

**Order (owner, 2026-12-20):** first an almost feature-complete test build of native tabs. The optimizations here wait
for the stable version. New features wait for the owner's pick after that.

**Reminder: a Fable research pass first** (owner). Before the stable work starts, have Fable go through OpenCode's source
and ours again: check what is written here, find what it missed (code worth taking, optimizations, better designs),
and put it in order. Give it this file and the questions under "Not verified".

OpenCode: https://github.com/anomalyco/opencode, MIT (copied code keeps its copyright and licence notice). Features read
at 2.6.5 (2026-12-19), source at commit `c3a0e3dea`. Links below start at
`https://github.com/anomalyco/opencode/blob/c3a0e3dea/`.

## Code and designs to borrow

| What | Where in OpenCode | For Switch | Size |
|---|---|---|---|
| Waking the agent when background work ends | `packages/core/src/tool/plugin/shell.ts` 44-51, 249-300; `packages/core/src/shell/result.ts`; PR #63699 | **In the first version, being built.** A `<background-result>` message enters the session and resumes it, unless the model already has the result; the tool text says not to poll | medium |
| Long command output in a file | `packages/core/src/tool-output.ts` (307 lines, TypeScript), the local part of `packages/core/src/shell/capture.ts` | Port `keepEnds` and `cutNote` in place of `middle_cut`: straight to disk, the model gets start and end (50 KiB or 2,000 lines) and the path; kept 7 days. Not in Switch's settings folder, which our Read refuses | small to medium |
| Giving freed memory back on Windows | `packages/desktop/apps/desktop/src/lib.rs` 100-230 | `HeapOptimizeResources`, then `HeapCompact`, on a background thread after a tab closes or a long turn ends. Only `windows-sys` features. Skip their 608-line scheduler | small |
| Segment heap | https://github.com/anomalyco/opencode-rune/pull/2685 | One line in the manifest. Their gains are over mimalloc, which we do not use; against the normal heap 6 to 9 MB at rest in two suites, almost nothing in others, higher peaks. Try, expect little | small |
| Smaller picture limits for hidden tabs | `packages/desktop/crates/session-view/src/images/budget.rs` | Idea only | small |
| Packing old messages of idle tabs | `packages/desktop/crates/opencode-kit/src/model/cold_chunks.rs` | Idea only: tied to their types. Our history is on disk, so unloading and rereading is simpler | medium |
| System prompt eligible for caching | PR #64542 | Built for ChatGPT sign-in with a session fallback. The owner's first live run accepted both forms at about 2,600 tokens. The longer comparison awaits a live run. | small |
| Shell settings for unattended use | release 2.6.4 | Turn off pagers, editors and git password prompts for commands | small |
| Read takes pictures and PDFs | docs, tools | Ours refuses binary files | small to medium |
| Recent messages kept word for word when compacting | docs, compaction | About 15,000 tokens; ours hides everything behind the summary. Touches decision E2: the owner's choice | small to medium |
| Dropped MCP servers reconnect on the next call | release 2.4.5 | No reconnect seen in `crates/agent/src/mcp.rs` | medium |

Feature candidates (goals, continuing a subagent, `/btw`, going on after a usage limit, diff comments, `@` files, forks,
worktree tabs) are in `NATIVE-AGENT-ROADMAP.md`, "Candidates from OpenCode, for later".

Skipped, with the reason: automations (large, spend usage unattended; look again after the wake-up), cache warming (costs
requests; the gateway keeps its process warm), background compaction (parked; OpenCode now has it on by default), git
snapshots for undo (E1; miss ignored files), nested subagents, Code Mode, plugins and language servers, a built-in
browser, image and video generation, dictation, web and phone access, sharing. OpenCode now allows almost everything
without asking; ours stays stricter on purpose. It made background the only way for subagents and its users want the
blocking way back (#64073): keep blocking as our default.

## Optimizations in Switch, for the stable version

`B/` is `bins/claude-switch/src/`, `A/` is `crates/agent/src/`. They touch the files of #165, #166 and the wake-up, so they
start after those are merged. Measure before and after each.

1. **Command output has no limit in memory** (`A/tools/bash.rs:113` collects all and cuts at the end): a command printing
   1 GB takes 1 GB or more. The output file above fixes it.
2. **Whole-conversation copies.** Each update while text streams clones the conversation and builds a second full copy
   (`B/native_chat.rs:1204-1211`, `A/session.rs:691`, `A/store.rs:99`), pictures included; each model step loads another
   (`A/store.rs:139`). Share messages with `Arc` and rebuild only the streamed part.
3. **Answers are held about six times:** store, port items, pane items (`B/view/model.rs:403`), row text, Markdown source
   and parsed text (`B/view/ui/rows.rs:641`, `B/view/preview.rs:79`).
4. **Hidden tabs release nothing.** `shown_changed` (`B/view/opencode/mod.rs:3449`) handles only unread marks; each tab may
   keep 48 MB of pictures (`B/view/model.rs:1032`).
5. **Finished subagents keep their whole session** until the tab closes (`A/subagents.rs:323`), though it is on disk too.
6. **Background shells** keep up to 1 MB each, even after they end (`A/tools/shells.rs:16`).
7. **The model catalogue**, roughly 10 MB kept and more while loading: the first native tab calls `takes_pictures`
   (`B/native_chat.rs:233`, `A/probe.rs:87`), which loads oi-kit's 9,945 models (6.7 MB of JSON) for good; prices use it
   too (`B/native_chat.rs:770`). Check whether oi-kit loads it by itself anyway.

Already good: only 12 Markdown answers keep their drawing data, shared by all tabs (`B/view/preview.rs:1549`). The CI memory
test would miss most of this: Linux only, one tiny file read repeatedly, the pane never opened.

## How OpenCode's desktop app is made

- Since 2.6.0 in Rust instead of Electron (PR #70567), on their own toolkit Rune (https://github.com/anomalyco/rune, MIT):
  GPU-drawn with a CPU fallback. Switch draws on the CPU (winit, parley, swash, softbuffer), so their view code does not
  fit. 76 workspace crates, about 880,000 lines. It talks to its server over HTTP, SSE and WebSocket.
- Lists are virtual. Idle tabs keep 16 to 24 recent messages plain and compress older ones; collapsed tool calls stay
  unparsed; shell views keep the last 64 KiB; highlighting is capped at 12 MB; pictures have shared limits that shrink on
  a tab switch and at rest.
- The headline is "as low as 40 MB CPU / 90 MB GPU in Windows Task Manager", without the server: two figures, not a
  range. Their own target is at most 200 MB active and about 100 MB idle in private working set
  (`packages/desktop/docs/memory-and-performance.md`).

## Measuring Switch against OpenCode 2.6.x on Windows

- `tools/agent-mem.ps1 -Name opencode` matches neither `opencode-desktop` nor `opencode-cli` (the server's name now), and the
  server is started detached. `-Name opencode-cli` counts nested processes twice and the workers' copies too. Use `-Id`.
- **Add up for OpenCode:** window, server tree, `opencode-pty`, MCP servers, shells. The browser engine separately, or off.
  **For Switch:** its process, MCP servers, shells.
- **Counters:** private bytes first; also private working set (Task Manager's figure) and GPU memory, dedicated and shared
  (`\GPU Process Memory(pid_*)`). Never their working set against our private bytes.
- **Two tables:** whole app against whole app, and the cost of each further tab. Subtract both baselines or neither;
  section 7 of `NATIVE-AGENT-PLAN.md` subtracts only Switch's.
- **Fair:** a fresh server used by nothing else, the same model, clone, window size and MCP servers, section 7's task and
  points, three runs, Switch's idle trimming noted. One case more: a command with about 200 MB of output.
- One reading on the owner's PC, not a comparison: an `opencode-cli` server at 4.6 GB private, Switch at 475 MB, sessions
  not counted. The server seems to matter far more than the window.

## Not verified

- How the 40 and 90 MB were measured, on which machine and with what open.
- Every saving above. Least certain as "missing in Switch": MCP reconnect, the `@` picker.
- Whether the longer ChatGPT sign-in comparison reads the developer message from cache.
- Whether the server detaches the same way in the installed 2.6.5 (read in the source only).
- Rune's fonts and GPU buffers.
