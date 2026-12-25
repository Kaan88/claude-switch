# What to borrow from OpenCode, and the memory work

> **Research of 2026-12-20, kept as reference; state on 2026-12-22.** Built and merged: waking when background work
> ends (#168), the cached system prompt (#175), recent messages kept when compacting (#174), full command output in a
> file, commands without pagers and prompts, pictures and PDFs in Read, MCP servers that reconnect (#173), and the
> feature candidates (`NATIVE-AGENT-ROADMAP.md`). Of the memory list: the harness and A (#178), command output and Read
> of D (#173), and opening a session off the window's thread, from G (#184). C was tried and taken out. The rest is
> open. File and line references are those of the day.

Three research passes on 2026-12-20, from docs, releases, issues and source only: neither app was run. Sizes in MB are
estimates calculated from the code until a table here says measured. "Missing in Switch" comes from reading ours at
`8fdfb3c6`.

**Order (owner, 2026-12-20):** first an almost feature-complete test build of native tabs. The optimizations here wait
for the stable version. New features wait for the owner's pick after that.

**The third pass** (2026-12-20, night) read OpenCode's desktop source and ours again, as the owner asked. Its corrections
and finds replace what it contradicted below: the memory work is one ordered list, "Found in the third pass" has what
the second one missed, and the 40 MB / 90 MB headline is gone, since it is in none of their source.

OpenCode: https://github.com/anomalyco/opencode, MIT (copied code keeps its copyright and licence notice, "Copyright (c)
2026 Anomaly", `packages/desktop/LICENSE`). Features read at 2.6.5 (2026-12-19), source at commit `c3a0e3dea`. Links
below start at `https://github.com/anomalyco/opencode/blob/c3a0e3dea/` (the third pass's paths sit under
`packages/desktop/`). Rune is a separate repository whose licence was not checked: nothing here takes its code.

## Code and designs to borrow

| What | Where in OpenCode | For Switch | Size |
|---|---|---|---|
| Waking the agent when background work ends | `packages/core/src/tool/plugin/shell.ts` 44-51, 249-300; `packages/core/src/shell/result.ts`; PR #63699 | **Built (#168).** A `<background-result>` message enters the session and resumes it, unless the model already has the result; the tool text says not to poll | medium |
| Long command output in a file | `packages/core/src/tool-output.ts` (307 lines, TypeScript), the local part of `packages/core/src/shell/capture.ts` | **Built (#173).** Port `keepEnds` and `cutNote` in place of `middle_cut`: straight to disk, the model gets start and end (50 KiB or 2,000 lines) and the path; kept 7 days. Not in Switch's settings folder, which our Read refuses. Item D below | small to medium |
| Giving freed memory back on Windows | `apps/desktop/src/lib.rs` 100-230; when, `apps/desktop/src/shell/maintenance.rs` 74-125, `memory_reclaim.rs` | `HeapOptimizeResources`, then `HeapCompact`, on a background thread. Their rule: a 90 s cooldown; only when private commit exceeds live by 48 MiB, or live dropped by 4 MiB (maintenance) or 16 MiB (active); a full rest after 10 s without a redraw, a pass every 5 minutes because streaming starves the rest. Skip their 608-line scheduler. Item L | small |
| Segment heap | https://github.com/anomalyco/opencode-rune/pull/2685 | One line in the manifest. Their gains are over mimalloc, which we do not use; against the normal heap 6 to 9 MB at rest in two suites, almost nothing in others, higher peaks. They also left mimalloc for the system heap on Windows and macOS, because it pinned memory (`apps/desktop/src/main.rs` 7-36, `lib.rs` 5-37): a reason to add no allocator. Try, expect little | small |
| Smaller picture limits for hidden tabs | `crates/session-view/src/images/budget.rs`, `cache.rs` 21-105 | Decode at display size (320 to 720 pt times the scale); 12 MiB of decoded pixels active and 1 MiB after a tab switch; an evicted picture keeps its encoded bytes, so handles stay valid. Item J | small |
| Finished subagent transcripts nobody opened | `apps/desktop/src/shell/tab_hibernate.rs` 1-27 | Dropped after 30 s and read again on a click: item I's design | small |
| Packing old messages of idle tabs | `crates/opencode-kit/src/model/cold_chunks.rs` | Idea only: tied to their types. Our history is on disk, so unloading and rereading is simpler | medium |
| System prompt eligible for caching | PR #64542 | ChatGPT sign-in uses a leading developer message and cache routing. The owner measured 99.9% cached reads with the Codex-style additions. | small |
| Shell settings for unattended use | release 2.6.4 | **Built (#173).** Turn off pagers, editors and git password prompts for commands | small |
| Read takes pictures and PDFs | docs, tools | **Built (#173).** Ours refused binary files | small to medium |
| Recent messages kept word for word when compacting | docs, compaction | **Built (#174).** About 15,000 tokens; ours hid everything behind the summary | small to medium |
| Dropped MCP servers reconnect on the next call | release 2.4.5 | **Built (#173)** | medium |
| Joining streamed pieces before the UI drains | `crates/opencode-kit/src/client/hub/coalesce.rs` 10, 118-160, 332 | Design, about 370 lines tied to their event type: text and reasoning pieces of one message are appended, tool progress replaces the last one, only the newest 64 entries are scanned, never across another kind of event. Ours is a few lines (item C) | small |
| An appended-only part is measured only at its new end | `crates/opencode-kit/src/model/transcript/append_proof.rs` 25, 38-46; `crates/session-view/src/timeline/row_height/text_scan/live.rs` 11-16 | Design, for the pane's layout at every streamed piece | small |
| Settled strings compressed | `crates/opencode-kit/src/model/tool/cold_str.rs` 1-28, 300 | Tool payloads and reasoning of 512 B or more, zstd level -1 once final, kept only under 7/8 of the size. Near-portable code (the best candidate for copied code); zstd is in our build through oi-kit | small |
| Freeing big values on a worker thread | `crates/opencode-ui/src/lib.rs` 53-65 | `drop_off_ui`: trivial code | small |
| Large results in the view | `crates/session-view/src/tools/log.rs` 221-224, `details.rs` 49-51, `console.rs` 267-274 | Over 2 MiB becomes a card with 256 bytes of each end; no line shaped past 4,096 bytes; highlighting only to 64 KiB | small |
| Opening a session | `crates/opencode-runtime/src/machines/pages.rs` 21-36 | The 12 newest messages first, then 20 per older page. Ours pages by prompts, the wrong unit for a session of many tool calls | small |
| Size locks at compile time | `docs/memory-and-performance.md` 22-36 | `const _: () = assert!(size_of::<T>() <= N)`, for `Item`, `Shown` and `Status` | small |
| Measuring | `strobe.json` 17-38, `perf/interactions-headless.bench.ts` 44-85, `perf/streaming.bench.ts` 65-89, `perf/pre-release.ts` | An isolated home folder, a run without a window from a fixture, a frame log, a streaming bench (51,200 bytes in 128-byte pieces every 8 ms), a gate with ship, block and inconclusive. Their runner is not in the repository and wants a bare-metal machine: the design of our harness, not its code | small |
| Their release profile | their workspace `Cargo.toml` | Fat LTO, one codegen unit (25 to 60 minutes a build) and PGO; ours is `opt-level = 2` without LTO. Thin LTO is worth one timed trial, not more | nothing |

Feature candidates (goals, continuing a subagent, `/btw`, going on after a usage limit, diff comments, `@` files, forks,
worktree tabs) are built; see `NATIVE-AGENT-ROADMAP.md`, "Candidates from OpenCode".

Skipped, with the reason: automations (large, spend usage unattended; look again after the wake-up), cache warming (costs
requests; the gateway keeps its process warm), background compaction (parked then, built since; OpenCode has it on by default), git
snapshots for undo (E1; miss ignored files), nested subagents, Code Mode, plugins and language servers, a built-in
browser, image and video generation, dictation, web and phone access, sharing. OpenCode now allows almost everything
without asking; so do native tabs since Open mode became their default (2026-12-22). It made background the only way for subagents and its users want the
blocking way back (#64073): keep blocking as our default.

## Memory and work in native tabs, in order

`B/` is `bins/claude-switch/src/`, `A/` is `crates/agent/src/`, as at `8fdfb3c6`. Gain: C = calculated from the code,
G = guessed. **Order: the harness, then A, C, B, H, E, D, I, G, K, J, F, L.** A, C and B are small and touch none of the
files the other branches rewrite; the rest start on top of the wake-up, tool-upgrades and goals stack. F is the largest
saving for very long sessions and the riskiest: late, with its own review.

| # | Item | Gain | Size, risk | Where | Collides with |
|---|---|---|---|---|---|
| A | **Done, 2026-12-20** (`native_chat/live.rs`; measured, "Numbers, below"). While an answer streams, update only the streamed items when the stored conversation's version is the same (the ids and the next place are remembered from the last full build) | C: no copy of the whole conversation per piece on the window's thread | small; low to medium, the hand-over from streamed to stored must stay exact | `B/native_chat.rs` 1204-1338 | goals, all-providers, long-turns, pane-tools edit the file elsewhere: textual merge only |
| C | **Tried and out again, 2026-12-20** (built, measured on the Linux VM, reverted: after A a stream costs the pane's frames, and halving the window's messages changed neither its busy time nor a drain's cost; "Numbers", below). Join wakes: one pending `Msg::OpenCode` at a time (a flag cleared at the drain; the toolkit's `Proxy::send` is winit's `send_event`, which joins nothing), and the text pieces of one message joined in the queue | C: drains from one per piece per tab to one under load | small; low to medium, a lost wake stalls a tab: needs a test | `A/session.rs` 174-203, `B/opencode_chat_tab.rs` 789-798 | wake-on-finish, tool-upgrades, goals (`session.rs`, `event.rs`) |
| B | **Opening done; display reads still to check.** `Store::read(\|c\| ...)`: `shown()` and the id lookups under the lock, no snapshot | C: one full copy less per build, per Write or Edit, per answered ask | small; low | `A/store.rs`, `A/session.rs` 340, 376, 604, 714, `A/tools/mod.rs` 397 | the same three rewrite `session.rs` and `tools/mod.rs`: on top of them |
| H | `turn_diff` on a worker; `Status` without the patches inside it (`Arc` for the diff, models and sessions) | C: no file reads or diffs on the window's thread; a status clone from MBs to bytes | small to medium; low | `B/native_chat.rs` 914, 1099-1135; `B/opencode_chat/types.rs` 654; `panels.rs` | pane-tools, goals |
| E | **Preview ring buffer done.** Still: wait for a shell's end without polling (`WaitForSingleObject` on the process handle, a blocking `wait` on Unix) | C: 50 wake-ups a second per running shell to 0; no megabyte moves | small to medium; medium, ending the tree while another thread waits | `A/tools/bash.rs` 245-258, 326-339; `shells.rs` 140-146 | as D |
| D | **Command output and Read done (#173).** Command output to a file; `Read` streaming by lines; `Grep` stopping at its limit | C: a 2 GB peak to under 10 MB for 1 GB of output; Read from 128 MB to the lines asked | medium; medium | `A/tools/bash.rs`, `shells.rs`, `read.rs` 55-62, `grep.rs` 90-107 | **hard**: the three above (`bash.rs` +260, `shells.rs` +486) and windows-sandbox. Read and Grep alone collide only with global-instructions (4 lines in `grep.rs`) and could go first |
| I | Finished subagents' sessions dropped 30 s after they end if nobody opened them, read again on a click | G: one conversation and one HTTP client per finished child | small to medium; low | `A/subagents.rs`, `B/native_chat.rs` 1138-1180 | the same three (`subagents.rs`) |
| G | **First half done (#184).** Sessions opened off the window's thread; a restored tab only when it is first shown | C: startup stops growing with the number of native tabs; G: tens to hundreds of ms per large session | medium; medium: asks, attention marks and background news of a tab not opened yet | `B/native_chat_tab.rs` 553-624, `B/resume_tabs.rs` 2631, `A/session.rs` 233-330 | all-providers, goals, cold-wait and windows-sandbox (all edit `native_chat_tab.rs`); the wake-up branch's orphans work needs every session at start: settle with it |
| K | Pictures downscaled on send to what the model reads; MCP results capped | C: every per-step copy inside oi-kit (five to seven) shrinks with it | small to medium; low to medium (quality) | the composer's send path, `A/tools/mod.rs` 373, `A/mcp.rs` | the same three (`mcp.rs`) |
| J | Hidden tabs drop row bodies and decoded pictures on `tab_left` after a delay; the port's picture cache gets a limit | G: MBs per hidden tab with a long transcript | medium; medium: scroll position and the unread line on return | `B/view/opencode/mod.rs` 3449, `B/view/ui.rs`, `B/view/model.rs` 1032, `B/native_chat.rs` 1261 | pane-tools |
| F | Compaction and undo as a small record (ids and the summary), not a whole-conversation line; the messages the model no longer reads archived out of the live `Conversation`, read from the file by pages | C: the store, the snapshots and the per-step copies stop growing past one context; the file stops growing quadratically | large: a format change that must still read old files; high | `A/compaction.rs`, `history.rs`, `store.rs`, `shown.rs`, `B/native_chat.rs` | the same three (`history.rs`, `shown.rs`, `session.rs`); prompt-cache (`history.rs`) |
| L | Heap compaction with OpenCode's thresholds; a segment heap trial | G: unknown; pays only once A to F stop the churn | small; low | `B/main.rs`, the manifest | windows-sandbox (`main.rs`) |
| M | The catalogue out of memory | C: about 10 MB, **only** with a patched oi-kit or a cut-down bundled file | medium; medium, a fork to keep | `A/probe.rs`, oi-kit | all-providers owns it, or it is dropped |
| N | **WebFetch connection reuse done.** Still: cache `shell_name()` and compress settled tool strings (`cold_str.rs`) | G: small each | small; low | `A/tools/bash.rs` 193, `fetch.rs` 53 | as D |

## Found in the third pass

What the second pass missed, then what it got wrong.

- **While an answer streams, every wake from any tab makes every streaming tab copy and rebuild the whole conversation on
  the window's thread.** `NativePort::build` (`B/native_chat.rs` 1204-1338) returns early only when the stored version is
  the same and nothing is streamed. Otherwise it does `snapshot()` (a deep copy, base64 pictures included), `shown()` (a
  second copy; tool results twice more inside it, `A/shown.rs` 57, 118), `item()` for every piece above the cutoff (a
  third copy and JSON work in `ToolCard::from_input`), a compare with the old items, then frees the old map. The store's
  version does not move during a stream, so all of it finds nothing but the new text. C: 4 to 8 MB copied and tens of
  thousands of allocations per piece in a 300K-token session, 26 MB more with ten 1 MB pictures, at 20 to 100 pieces a
  second. The page limit does not help: `PAGE_PROMPTS = 40` counts prompts, and `shown()` is always the whole
  conversation. Items A, then C.
- **Compaction keeps everything in memory for good:** every earlier message stays in the live `Conversation`, invisible
  to the model (`A/compaction.rs` 16-28), so the store, every snapshot and every per-step load carry the whole session.
  Each compaction and each committed undo writes the whole conversation as one JSONL line (`A/history.rs` 92, op
  `replace`), and `History::open` parses each such line into a `Value`, clones it and converts it (`:296`, `:353`). Item F.
- **Per model step, inside oi-kit,** five to seven copies of the conversation are alive together, pictures included
  (`load`, `messages_for_provider`, `agent_visible_messages`, `fix_conversation`, the request JSON and its bytes). Not
  ours without patching oi-kit: our levers are K and F.
- **`Status` is cloned whole on every change and held twice**, port and pane (`B/native_chat.rs` 914). It carries the
  Files panel's patches (up to 256 files of 512 KiB), the models, the sessions and the outbox, and a `Usage` event sets
  it at every model call. Item H. **Other whole-conversation copies:** every Write and Edit builds `shown()` to find the
  last prompt's id (`A/tools/mod.rs` 397-402); two snapshots at open and one per answered ask (`A/session.rs` 258, 309,
  604). Item B.
- **On the window's thread:** opening a native tab (`B/native_chat_tab.rs` 553-624, once per restored tab at startup)
  reads and parses the whole session file, takes two snapshots, reads the skills folder, AGENTS.md and the git branch,
  scans `PATH` for `pwsh.exe` (not cached), builds an HTTP client, loads the catalogue (the first tab), runs `turn_diff`
  and the first full build: item G. `turn_diff` reads and diffs each changed file there at every turn's end: item H. The
  pane's layout walks all rows at every model revision and re-parses the streaming answer whole at every piece
  (`B/view/ui.rs` 949-1003); `B/view/chat/stream.rs` was not read to the end.
- **Tool output:** Read loads up to 64 MB and copies it once more as text, also for `offset` and `limit` reads (128 MB a
  call); Grep in `content` mode collects every matching line of a file before it checks the limit; MCP results have no
  size limit; WebFetch builds an HTTP client per call. Items D, K, N.
- **Wake-ups:** every running shell polls 50 times a second for its whole life (`A/tools/bash.rs` 245-258, 326-339) and
  a foreground command holds one of the runtime's 8 blocking threads; past 1 MB each 8 KiB read of a background shell
  moves the whole megabyte (`A/tools/shells.rs` 142-146). Item E. Idle tabs are quiet.
- **The catalogue:** oi-kit loads it by itself on the first model request, on both formats. Taking Switch's two calls
  out (`B/native_chat.rs` 233, 770) saves no memory, it only moves the 6.7 MB of JSON off the window's thread. Item M.

Wrong in the second pass: the fix it proposed for the copies, "share messages with `Arc`" (`Conversation` is oi-kit's
`Vec<Message>`, and `Loaded::conversation()` hands out a real one); "answers are held six times" is true of tool inputs
but not of tool results, which the pane cuts to 10 lines (`B/native_chat.rs` 1450); the 48 MB per hidden tab is
`MemoryCache::new(48 * 1024 * 1024)`'s cap as named (`B/view/model.rs` 1032), unchecked against its definition. Right, and
now items D, I and E: command output, finished subagents, background shells. Already good: only 12 Markdown answers keep
their drawing data, shared by all tabs (`B/view/preview.rs` 1540-1549); pictures in the pane are an `Arc`. The CI memory
test would miss most of the above: Linux only, no pane, a 40-line file read 150 times (`crates/agent/tests/memory.rs`).

## How OpenCode's desktop app is made

- Since 2.6.0 in Rust instead of Electron (PR #70567), on their own toolkit Rune (https://github.com/anomalyco/rune, MIT):
  GPU-drawn with a CPU fallback. Switch draws on the CPU (winit, parley, swash, softbuffer), so their view code does not
  fit. 76 workspace crates, about 880,000 lines. It talks to its server over HTTP, SSE and WebSocket.
- Lists are virtual. Idle tabs keep 16 to 24 recent messages plain and compress older ones; collapsed tool calls stay
  unparsed; shell views keep the last 64 KiB; highlighting is capped at 12 MB; pictures have shared limits that shrink on
  a tab switch and at rest.
- Their only written targets are at most 200 MB active and about 100 MB idle, with no machine named
  (`packages/desktop/docs/memory-and-performance.md`). The "40 MB CPU / 90 MB GPU in Task Manager" of the second pass is
  in none of their desktop source at that commit, docs included: compare Switch only with itself, before and after. Their
  counters are Windows private working set plus `PrivateUsage`, Linux `RssAnon` and macOS `phys_footprint`
  (`apps/desktop/src/shell/perf/process.rs` 71-75).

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

### The harness, for Switch against itself

`bins/claude-switch/src/native_chat/mem.rs` is an ignored test of the window's crate, so the normal test run never
runs it. Behind it, `crates/agent/src/fixture.rs` (feature `fake`, never packaged) writes saved sessions of a chosen
size and shape, with made-up text.

- **Windows:** `tools/mem-harness.ps1`, the release profile in a disposable profile, as `test-release-workspace.ps1`
  has it; through the queue, `windows-ci --wait exec powershell.exe -NoProfile -ExecutionPolicy Bypass -File
  tools/mem-harness.ps1`.
- **Linux:** `linux-ci --wait exec bash -c 'cargo test --release --locked -p claude-switch --bin claude-switch -- --
  --ignored --nocapture memory_harness'`.
- **GitHub's runners, both systems:** the CI workflow started by hand with `before` (a commit) given, as
  `gh workflow run ci.yml --ref <branch> -f before=<commit>`, and `after=<commit>` when it is not the branch's
  head. Every job of such a run is in it, and its two Memory harness jobs measure the commits in the release
  profile on the Linux and the Windows runner, with both tables in the run's summary and its artifacts. A
  workflow of its own cannot be started from a branch: GitHub knows only the files on `main`.

It opens no window. It is the window's thread: a tab's pane over the scripted gateway's session, drawn offscreen; each
wake is one `Msg::OpenCode`, which drains, and a frame follows once no message waits, as the loop paints when its queue
is empty. Five cases: idle; 10 tabs of 150 calls; one long session (about 1.3 MB of text in 450 calls, compacted twice:
opened, then the streamed answer into it and the same into a new tab, so the cost of one piece can be compared); a
command printing 200 MB in the foreground and in the background; 10 prompts of a 1 MB PNG, then the streamed answer.
It prints private bytes (`PrivateUsage` on Windows, `RssAnon` on Linux), and per drain that gave updates the port's time
and the thread's allocations and KB, counted by an allocator in that test binary alone. A state (before, after, closed) is
read after `malloc_trim` on Linux, which gives freed memory back: without it a tab opened into a heap that held a closed
one seems to cost nothing. Peaks are sampled as they come.

Its numbers are not the app's (no window, toolkit or fonts beyond the one pane, and every allocation is counted, which
the app's are not): they compare one revision of the port and the pane with another, on one machine, and Linux's are
not Windows's. OpenCode's bench and targets are the design; the targets below are ours, from the plan's D6.

| Case | Target |
|---|---|
| Idle | 0 wake-ups a second from native code |
| 10 tabs | First tab at most 60 MB over baseline, each further at most 25 MB (D6); open under 50 ms a tab on the window's thread |
| Long session | Private bytes at most baseline + 60 MB at peak; a drain under 2 ms and not growing with the session's length; file open under 150 ms |
| Long tool output | Peak growth under 10 MB; back within 5 MB afterwards |
| Pictures | Peak at most 3 times the pictures' size over the store; no growth per piece; a hidden tab back to at most 2 MB of decoded pixels |

#### Session opening and command previews, December 2026

The release harness on the same Linux cloud computer compared `4dd5038b` with `b9edecb0`.
Both revisions give the scripted gateway picture support. With unknown support the first image
stayed unsent and the original run timed out on both Windows and Linux. All five workloads ran
with the corrected fixture. No timeout, prompt count or production permission changed.

| Measurement | Before | After |
| --- | ---: | ---: |
| Median allocations to open a saved tab with 150 calls | 103,927 | 93,124 |
| Allocations to open the 964-message history | 417,159 | 383,832 |
| Private memory growth opening that history | 8.7 MiB | 8.7 MiB |
| Foreground command peak above start, 200 MiB output | 4.4 MiB | 4.8 MiB |
| Background command peak above start, 200 MiB output | 3.1 MiB | 3.3 MiB |

**B.** Read only the answer needed from the store. Opening a saved session no longer takes
three whole-conversation copies for Undo, news and pending requests. The reduction is in
allocation traffic. The long session still took 230 ms to open, above the 150 ms goal.

**E.** The process peaks above did not improve. The preview itself did. Seven isolated optimized
runs fed the same 200 MiB in 8 KiB chunks to both implementations. The tail reserved 61,440 bytes
before and 30,720 after in each run. The wraparound test covers the head and tail boundary, a
partial read and a single large burst. Command waiting and process-tree cancellation are unchanged.

**N.** The separate release test `memory_harness_webfetch_keep_alive` in the agent library requested
eight distinct loopback pages. Revision `02c2eb44` opened eight sockets. Revision `dd73b20a` used
one. This measures connection reuse only. The current test checks for reuse across eight requests
while allowing another socket when a connection has not yet returned to the pool. The client is
rebuilt on the first call after 60 seconds to pick up new proxy settings. A controlled clock tests
the boundary and failure recovery. Shell discovery still reads PATH, so the name in the
prompt follows the shell available to the command.

**L.** The segment heap experiment was removed from this change. No application manifest
change is needed for B, E or N. Heap scheduling was not measured by the short idle workload.

**Other items reviewed at df4e874f.** D already writes output to disk, streams Read and stops
Grep at the limit. The display half of B, the diff and status panels (H), child history (I),
hidden transcript caches (J), paging older messages (F) and cold string storage (N) overlap the
pending shared decoder and session changes. Compaction already has a marker and Undo a cut
record. No file format changed. G still needs pending approvals and background news on restore.
K needs a large-picture send and MCP workload. The harness injects small pictures after the
composer, so it cannot demonstrate a gain from changing image quality or truncating results.

#### Numbers, before and after

Three machines, each column measured at the commit in its head with the harness as it was there, in the release
profile on stable (`RssAnon` after `malloc_trim` on Linux, `PrivateUsage` on Windows). The Linux VM's (a secondary job
of four CPUs) has the before only: its disk filled before A could be measured there. GitHub's runners have before and
after alike, in one run of the workflow started by hand (above): Linux is `ubuntu-26.04`, Windows `windows-latest`, four
runners of four vCPUs.

| Case | The Linux VM: before, `7feb0c74` |
|---|---|
| Idle, no tab | 3.4 MB |
| Idle, 1 tab, 3 s | first tab +14.3 MB; open 58 ms in 310,593 allocations, first frame 11 ms; 0 wakes in 3 s |
| 10 tabs of 150 calls, 3 s | first tab +5.1 MB, each further +4.7 MB; open 9 ms a tab (max 9, 88,717 allocations), first frame 14 ms; 0 wakes in 3 s |
| Long session, opened (file 3.51 MB, text 1.32 MB in 964 messages, 512 shown) | +8.2 MB; 87 ms in 379,871 allocations; first frame 20 ms |
| Long session, the stream (51,200 B in 400 pieces, one every 8 ms) | 239 drains with updates and 166 empty, 139 frames; per drain 2.5 ms (max 4.3), 30,084 allocations (max 55,005), 8.2 MB; the thread busy 3,292 of 3,306 ms; first text drawn at 183 ms |
| New tab, the same stream | 220 and 184 drains, 219 frames; per drain 0.0 ms, 26 allocations, 46 KB; the thread busy 3,256 of 3,296 ms, in frames of 14.7 ms; first text at 12 ms |
| Command output of 200 MB, foreground | +403.7 MB at the peak, +5.7 MB a second after |
| The same, background | +1.6 MB at the peak, +0.0 MB after |
| Pictures, 10 prompts of a 1.03 MB PNG | +64.2 MB, 6.2 times the pictures |
| Pictures, then the stream | 403 drains with updates, 402 frames; per drain 2.2 ms, 389 allocations, 28.2 MB; the thread busy 1,532 of 3,352 ms; hidden 1 s: 0 MB released |

| Case | Linux runner: before, `7feb0c74` | Linux runner: after A, `d7d56e5d` |
|---|---|---|
| Idle, no tab | 3.4 MB | 3.4 MB |
| Idle, 1 tab, 3 s | first tab +14.4 MB; open 66 ms in 310,718 allocations, first frame 10 ms | +14.4 MB; open 65 ms in 310,722 allocations, first frame 6 ms |
| 10 tabs of 150 calls, 3 s | first tab +5.1 MB, each further +4.7 MB; open 16 ms a tab (max 16, 88,769 allocations), first frame 22 ms | +5.1 MB, each further +4.7 MB; open 16 ms a tab (max 149, 88,744 allocations), first frame 22 ms |
| Long session, opened (file 3.51 MB) | +8.1 MB; open 151 ms in 379,923 allocations, first frame 32 ms | +8.2 MB; open 159 ms in 379,710 allocations, first frame 32 ms |
| Long session, the same stream | 231 drains with updates and 173 empty, 65 frames; per drain 3.5 ms (max 6.8), 30,084 allocations (max 30,177), 8.2 MB; the thread busy 3,278 of 3,292 ms; first text drawn at 139 ms | 122 and 282 drains, 121 frames; per drain 0.0 ms (max 9.6), 4 allocations (max 54,727), 43.5 KB; the thread busy 3,300 of 3,309 ms, in frames of 25.8 ms; first text at 69 ms |
| New tab, the same stream | 129 and 274 drains, 127 frames; per drain 0.0 ms, 26 allocations, 45.3 KB; the thread busy 3,285 of 3,306 ms, in frames of 25.2 ms; first text at 14 ms | 129 and 276 drains, 128 frames; per drain 0.0 ms, 4 allocations, 38.2 KB; the thread busy 3,265 of 3,286 ms, in frames of 25.1 ms; first text at 14 ms |
| Command output of 200 MB, foreground | +405.8 MB at the peak, +5.6 MB a second after | +407.7 MB at the peak, +5.8 MB a second after |
| The same, background | +1.7 MB at the peak, +0.0 MB after | +1.6 MB at the peak, +0.0 MB after |
| Pictures, 10 prompts of a 1.03 MB PNG | +34.1 MB, 3.3 times the pictures | +58.5 MB, 5.7 times the pictures |
| Pictures, then the stream | 403 drains with updates, 402 frames; per drain 2.2 ms (max 17.9), 389 allocations, 28.2 MB; the thread busy 1,894 of 3,364 ms; hidden 1 s: 0 MB released | 403 drains with updates, 403 frames; per drain 0.0 ms (max 18.2), 17 allocations (max 493), 1.9 KB; the thread busy 994 of 3,361 ms; hidden 1 s: 0 MB released |

| Case | Windows runner: before, `7feb0c74` | Windows runner: after A, `d7d56e5d` |
|---|---|---|
| Idle, no tab | 2.1 MB | 2.1 MB |
| Idle, 1 tab, 3 s | first tab +15.2 MB; open 70 ms in 305,700 allocations, first frame 286 ms | +14.7 MB; open 64 ms in 305,704 allocations, first frame 14 ms |
| 10 tabs of 150 calls, 3 s | first tab +6.9 MB, each further +5.0 MB; open 13 ms a tab (max 17, 85,090 allocations), first frame 23 ms | +6.1 MB, each further +5.1 MB; open 13 ms a tab (max 14, 85,071 allocations), first frame 23 ms |
| Long session, opened (file 3.54 MB) | +8.6 MB; open 158 ms in 378,873 allocations, first frame 33 ms | +10.6 MB; open 158 ms in 378,666 allocations, first frame 32 ms |
| Long session, the same stream | 259 drains with updates and 145 empty, 62 frames; per drain 4.5 ms (max 7.7), 30,084 allocations (max 30,177), 8.2 MB; the thread busy 3,379 of 3,383 ms; first text drawn at 44 ms | 137 and 268 drains, 136 frames; per drain 0.0 ms (max 12.9), 4 allocations (max 54,731), 41.5 KB; the thread busy 3,391 of 3,396 ms, in frames of 24.5 ms; first text at 40 ms |
| New tab, the same stream | 137 and 267 drains, 137 frames; per drain 0.0 ms, 26 allocations, 44.8 KB; the thread busy 3,382 of 3,393 ms, in frames of 23.7 ms; first text at 15 ms | 141 and 263 drains, 139 frames; per drain 0.0 ms, 4 allocations, 39.5 KB; the thread busy 3,348 of 3,361 ms, in frames of 23.7 ms; first text at 15 ms |
| Command output of 200 MB, foreground | +490.5 MB at the peak, +0.0 MB a second after | +443.3 MB at the peak, +0.7 MB a second after |
| The same, background | +0.6 MB at the peak, +0.0 MB after | +0.3 MB at the peak, +0.0 MB after |
| Pictures, 10 prompts of a 1.03 MB PNG | +7.1 MB, 0.7 times the pictures | +7.9 MB, 0.8 times the pictures |
| Pictures, then the stream | 265 drains with updates, 4 frames; per drain 12.6 ms (max 18.7), 390 allocations, 28.2 MB; the thread busy 3,411 of 3,544 ms; hidden 1 s: 0 MB released | 404 drains with updates, 403 frames; per drain 0.0 ms (max 23.0), 17 allocations (max 493), 1.9 KB; the thread busy 1,097 of 3,533 ms; hidden 1 s: 0 MB released |

What the before columns say, in two lines: the port's whole-conversation copy per piece is as calculated (30,084
allocations and 8.2 MB a piece in the long session, 26 allocations and 45 KB in a new one), and once the port is quick
the pane's frame is the next limit: about 15 ms a frame in a new tab on the VM and 25 ms on the runners, so a stream
of 125 pieces a second keeps the thread busy drawing (item "Layout", not in this round). The tool output, the
background shell's 1 MB and the hidden tab's pictures are as calculated too.

What after A says: a piece copies nothing of the conversation. In the long session 30,084 allocations and 8.2 MB a
piece became 4 and 42 KB (the most one drain makes, 54,731, is a whole build where a step is stored), and in the tab
with ten pictures 28.2 MB became 1.9 KB. There the window's thread was busy 1.9 s of the stream's 3.4 s on the Linux
runner and is 1.0 s, and on the Windows runner 3.4 s and 1.1 s, drawing 4 frames before and 403 after. The first text
of a long session's answer is drawn at 69 ms instead of 139 on Linux, at 40 instead of 44 on Windows. The long
session's stream keeps the thread as busy as before, in frames of 25 ms: the pane's frame is the limit now. Two cells
are not alike within a run's noise and are not A's as the code reads: the Windows runner's first frame of the first
runner (286 ms, then 14 ms) and the Linux runner's pictures' prompts (34 MB, then 58 MB); neither is measured well yet.

What C says, and why it is out again: on the Linux VM, in the release profile, the head without C and the head with
it (one wake at a time, the pieces of one message joined), one run each. In the long session's stream the window
handled 404 messages before and 197 after, and drained nothing in 200 of the first against 1 of the second; its
thread was busy 3,282 of 3,291 ms before and 3,374 of 3,384 after, drawing 203 and 196 frames, and a drain with
updates cost 4 allocations and 43.7 KB before, 42.5 after. In a new tab 402 messages became 204, and the thread 3,253 of
3,293 ms became 3,312 of 3,351. With the pictures 403 stayed 403 (the frames are 1.3 ms there, so no message ever
waited), and the thread 661 ms became 713. The first text of the long session's answer was drawn at 126 ms before
and 48 after: one sample each, between the 40 and 183 of the other runs. So after A the messages were half and
nothing else moved: a stream's cost is the pane's frames. The gain C was calculated for is under load, several
tabs streaming while every message drains every tab, and the harness has no such case; it would need one before C
is tried again.

## Not verified

- Every saving above but A's until the harness measures it: calculated or guessed.
- Whether C pays with several tabs streaming at once: the harness has one streaming tab, and there C changed no time
  and no cost after A.
- `B/view/chat/stream.rs`, the Markdown parser's cost per streamed piece, and `MemoryCache`'s definition.
- The uncommitted work in the worktrees beyond their committed diffs against `main`; the collisions above are judged
  from those. Whether the all-providers work in progress already patches oi-kit for the catalogue.
- The app's older 5 s poll and its cost at rest. macOS and Linux behaviour of every item (read for Windows first).
- Whether the server detaches the same way in the installed 2.6.5 (read in the source only). Rune's fonts and GPU buffers.
