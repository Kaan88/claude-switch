> **Roadmap, updated 2026-12-19 with what was built and decided.** First written by Fable before any
> of it was built; section 1 now says where each item stands, and sections 3 to 9 keep the original
> reasoning with notes added as items were built. M1 is the plan
> ([NATIVE-AGENT-PLAN.md](NATIVE-AGENT-PLAN.md), N0 to N9). `B` = `bins/claude-switch/src`, `C` =
> `crates/core/src`. Days are focused days with agents coding and the owner reviewing. Carrying on
> from another machine: [NATIVE-AGENT-HANDOFF.md](NATIVE-AGENT-HANDOFF.md).

# Roadmap: from the first native tab to retiring OpenCode

## 1. Milestones and where they stand

States: **merged** (in `main`), **needs the PC** (merged, but only tested here; the owner's PC is
the real test), **building**, **not started**, **owner's word** (waits on the owner deciding).
Nothing is released or tagged; that is the owner's call after the Fable review.

### M1. The first native tab (the plan, N0 to N9): merged

| | Item | State |
|---|---|---|
| N0 | oi-kit pinned, builds on three systems, licence notices | merged |
| N1 | Model client: Anthropic Messages and OpenAI Chat Completions through the gateway | merged |
| N2 | Agent loop, fake provider for tests | merged |
| N3 | Read tools | merged |
| N4 | Write tools and Bash, ask every time | merged |
| N5 | System prompt | merged |
| N6 | Settings › Native agent: endpoints, key in the credential store, models | merged |
| N7 | The native tab in the OpenCode chat pane | merged |
| N8 | Handover out of a native tab | merged |
| N9 | Memory comparison: `tools/agent-mem.ps1` built | needs the PC (the numbers) |

### M2. A tab to leave working: merged

| | Item | State |
|---|---|---|
| P1 | Saved rules and Always: command prefixes and path patterns per folder, a per-tab switch for edits in the folder (E3) | merged |
| P2 | Codex's dangerous-command checks behind the rules | merged |
| P3 | Reject with a reason | merged |
| P4 | Steer, queue, Take back, Stop and send now | merged |
| P5 | Question forms | merged |
| P6 | To-dos and the Tasks panel | merged |
| P7 | Model picker with the gateway's effort levels | merged |
| P11 | Every provider of oi-kit in Settings (E14) | built in PR #171; saved keys bound to their origin, first saves recoverable, replacement keys refreshed before requests, model windows read with the inventory, and picture sends wait for lookup and allow unknown custom gateway names |
| P8 | Pictures in prompts | merged |
| P9 | Context panel: tokens and an estimated cost (E9) | merged |
| P10 | Notifications, kept over a restart | merged |
| | Out from behind `--native-agent`: in the menu and palette, marked experimental | merged |
| | Gateway session header `model-gateway-session` (claude-workers #53) | merged |

### M3. Sessions and undo: merged

| | Item | State |
|---|---|---|
| S1 | Native sessions in the Sessions list and Ctrl+K, titles | merged |
| S2 | `/sessions`, `/model`, custom commands from Claude Code's folders (E4) | merged |
| S3 | Undo and redo from copies of edited files (E1) | merged |
| S4 | Files: the turn's diff | merged |
| S5 | Background shells and the Shells panel (no Stop button in the panel yet) | merged |
| S6 | Earlier pages for long conversations | merged |

### M4. Subagents, MCP, workers, browser, ChatGPT sign-in

| | Item | State |
|---|---|---|
| A1 | Subagents: Task tool on the tab's model or one the call names, 4 at once, `/subagents N` (E10) | merged |
| A2 | Agent files from Claude Code's `.claude/agents`, model and effort per agent | merged |
| A3 | MCP client | merged |
| A4 | MCP in Settings: Switch's own list, one-time import from OpenCode, a project's `.mcp.json` server only once allowed (E5) | merged |
| A5 | Workers bridge cards | needs the PC |
| A6 | Browser: OpenCode Browse as an MCP server, Chrome and Firefox (added 2026-12-19) | needs the PC |
| A7 | ChatGPT sign-in: OpenAI's docs say it is open to local and open-source apps | merged |
| A8 | Responses wire format | signed-in requests use typed developer input and stable cache routing. Responses sessions keep endpoint-scoped reasoning and can retry without it after an explicit refusal |
| A9 | "Sign in with ChatGPT": OAuth in the browser, tokens in the credential store, refresh | owner measured 99.9% cache reads with the Codex-style additions. The native Session test covers tool steps, later turns and reopening |

### M5. Long sessions, in and out: merged, one needs the PC

| | Item | State |
|---|---|---|
| L1 | Compaction on Switch's own handover writer and the Settings handover model (E2); the Settings point is the cap; an early summary from half the point once the tab has waited its endpoint's cold wait; "Wait for a cold cache" in Settings, per endpoint | #166 covers stale history in both readers, endpoint changes and retries |
| | "Errors and fixes" field in the handover summary, shared with Claude tabs (E2) | merged |
| L2 | Handover into a native tab | merged |
| L3 | A native endpoint as summary writer and search model | merged |
| L4 | One-off conversion of the owner's OpenCode history: `crates/agent/examples/convert_opencode`, not a feature (E6) | needs the PC (the run) |
| L5 | WebFetch | merged |
| L6 | Skills from Claude Code's folders | merged |
| L7 | Docs: `docs/NATIVE-AGENT.md` and the README. The default flip waits on the owner (E7) | merged; flip is owner's word |
| L8 | Memory comparison again with subagents and MCP running, fixes from use | needs the PC |
| L9 | WebSearch: providers in Settings (SearXNG, Brave, Tavily, Exa), SearXNG first (E8) | merged |

### M6. After M5

| | Item | State |
|---|---|---|
| | Sandbox for commands with a per-tab auto mode (E11, owner said start 2026-12-19): Linux (Landlock and seccomp) and macOS (sandbox-exec) | merged |
| | [Windows sandbox](NATIVE-WINDOWS-SANDBOX.md) with Microsoft MXC ProcessContainer | off pending approval |
| | Headless binary on `crates/agent`, for claude-workers as an engine: `claude-switch-headless` ([NATIVE-AGENT-HEADLESS.md](NATIVE-AGENT-HEADLESS.md)). The bridge's side is separate work | built, with one writer per session, tests for recovering tool results before continuing, and a check for staged undo before sending |
| | Native submission recovery with one ID from checkpoint to history | built, with queued prompts recovered for review and recorded prompts skipped |
| | Global instructions and skills of Switch's own, with notices about long files (E13) | built, in review; automatic loads share the session's checks, startup has a bounded global read, model picks wait through startup, retry and restored approvals, and rebuilds preserve the prompt |
| | Removing the OpenCode chat backend | owner's word (E7) |
| | Summarising in the background | built for native tabs and headless jobs |

**The freeze is lifted for native tabs** (owner, 2026-12-20, night): "do all items related to native tabs now", and "if
native tabs finish before 9 am, make a release and start on other items". There is no separate test build. The release
needs **every** item below, OpenCode candidates included; otherwise it waits for the owner. Windows auto mode is in it
only if every protection test passes in the VM and the outside review is clean, off until switched on in a tab.

| Branch | Items |
|---|---|
| `native/headless-binary` (#165), `native/cold-wait-per-endpoint` (#166), `native/wake-on-finish` (#168), `native/all-providers`, `native/global-instructions`, `native/prompt-cache`, `fix/transcript-record-types`, `native/windows-sandbox-mxc` (#167) | under way before the night. The prompt cache's trial (`cache_trial`) is bounded after its review: at most nine requests including retries, with a 600,000 input-token budget based on reported usage and estimates. It stops when input usage is missing and runs no tool. Headless resumes distinguish saved endpoint names. Forks track their own job receipts. Commands mask keys before buffering and paging and check each requested range against current keys before delivery |
| `native/chatgpt-signin-check` | The owner measured 99.9% cache reads at 14,000 tokens with the Codex-style request additions. The native Session check is ready for the next live run |
| `native/long-turns` | Mid-turn compaction and a single retry on context overflow built for native tabs and headless jobs. The model keeps up to a quarter of the point (15,000 recent tokens at most) in whole exchanges. The verified session model summarizes in one request with the existing prompt prefix and carries exact findings forward. Overflow splits long evidence without cutting the middle and drops the oldest findings first. Each summary request rechecks the destination. Worker notices stay out of prompt recall. Retried handovers respect Stop. Automatic delivery keeps the verified client for the handover turn and drops it on refusal. A successful key write invalidates the affected tabs. Handovers keep pasted headings separate and identify the source archive. Empty summaries get one clearer request and a local fallback. SessionHistory searches and rereads this session. Outside writers cache finished parts and their merges in the background. Undo crosses old and new summaries, tool screenshots and older rejection reasons survive, outside writers report usage and each subagent uses its own known window. The turn stops after two ineffective summaries or 1,000 ordinary model calls by default |
| `native/pane-tools` | `@` file picker, `/btw`, comments on diff lines, fork from an earlier prompt, a tab in a new worktree, running entries at the top of the side panel |
| `native/tool-upgrades` | Full text of cut command output in a file, no pagers, editors or password prompts, Read for pictures and PDFs, MCP reconnect, "once, this session, always" after an auto mode block, what the Fable review left |
| `native/goals` | Goals with a separate reviewer, continuing a subagent (also in the background; blocking stays the default), going on after a usage limit |
| after the Fable research | the memory round (`OPENCODE-BORROW.md`) |

Not in it: the Settings redesign (with the owner), MXC on Linux and macOS (after Windows is stable).

Agreed on 2026-12-20 for the first usable version:

- **Waking the agent when background work ends** (a command or a worker job). The owner: "crucial,
  must be added in first version." Built (2026-12-20, `docs/NATIVE-AGENT.md`, "Background
  work"), after OpenCode; not yet tried with the real bridge and a real model. Subagents still block.
  Each session saves a ledger of starts and endings. Notices and explicit reads carry the result ID
  and byte range. Compaction and handover take unanswered results when the summary is applied,
  including work that ended while it was being written. Receipts use stored byte ranges. A wake retries a failed key read once. Running waits keep their bridge and appear in the new tab’s Shells panel; a handover shares a server only while its connection is live, a cancelled call is let go of after five seconds, and a call matches background work of its own connection. A failed save blocks the change.
- **Global instructions and skills folders of Switch's own** (E13), Claude's as the fallback; 64 KiB of
  project instructions, with a notice when a file is cut or grows long.
- **The system prompt must be cached** with ChatGPT sign-in: OpenCode found that GPT-6.2 does not cache
  `instructions` ([#64542](https://github.com/anomalyco/opencode/pull/64542)). Measured first, fixed if so.

The comparison with OpenCode 2.6's Rust desktop app and the code to borrow are in `OPENCODE-BORROW.md`.

**The test is real work** (owner, 2026-12-20): the development of Switch itself goes on in a native tab of the test
build. What that needs, to be checked before the move:

- a handover from the Claude tab into a native tab ("In native agent"), Claude and GPT through the gateway;
- the claude-workers bridge, with jobs of up to 4 hours: started, messaged, cancelled, and the agent woken by their
  answers (a call to an MCP server ends after 10 minutes today);
- subagents on another model, skills, the global and project instructions;
- the owner's standing rules for Switch: they are in Claude Code's memory folder, which native tabs do not read, so
  they go into this repository's `AGENTS.md`;
- the test build in a folder of its own, so that building Switch never replaces or ends the running one;
- the way back: the session handed over to a Claude tab if the test build fails.

### After native tabs are stable on Windows

| | Item | State |
|---|---|---|
| | Linux and macOS: auto mode's sandbox moves from our own Landlock, seccomp and `sandbox-exec` rules to MXC (bubblewrap, Seatbelt), so all three systems use one borrowed sandbox | not started |

It needs MXC proven on Windows first, without telemetry. To settle then: on Linux bubblewrap may have
to be installed, and some distributions restrict the user namespaces it needs; where it cannot run,
auto mode is not offered and commands ask. The current sandbox stays until then.

### Candidates from OpenCode

All agreed by the owner on 2026-12-20 and being built (M6 above). Read on 2026-12-20 from the docs, releases
and issues of OpenCode 2.6.5 (CLI and desktop), not by running it. "Missing" is from reading our code.

| | Candidate | Today in native tabs | Source |
|---|---|---|---|
| 2 | Goals, with a separate reviewer that says when the goal is met | Only in Claude tabs | [#59437](https://github.com/anomalyco/opencode/pull/59437) |
| 3 | Continue a subagent with its context; optionally in the background (blocking stays the default) | Task blocks and is one-shot | [#64073](https://github.com/anomalyco/opencode/issues/64073) |
| 4 | `/btw`: a side question that is not added to the conversation | Native tabs use the effective model context in a tool-free request, disclose trimming and token usage, and cancel the request on tab close | [docs](https://opencode.ai/docs/cli/tui) |
| 5 | Continue after a usage limit | The tab says the account is out of usage. Needs the reset time from the gateway | [#43126](https://github.com/anomalyco/opencode/issues/43126) |
| 6 | Comment on lines of a diff | Select lines in the current diff and add comments to the message draft | [#64410](https://github.com/anomalyco/opencode/pull/64410) |
| 7 | `@` file picker in the message box | Native tabs complete relative paths with ignore rules and a bounded background scan | [docs](https://opencode.ai/docs/cli/tui) |
| 8 | Fork from an earlier prompt | A new tab replays the journal up to the prompt and opens it as a draft, with its own live jobs and permission switches off | [2.6.0](https://github.com/anomalyco/opencode/releases/tag/v2.6.0) |
| 9 | Start a tab in a new worktree | The native tab menu creates a linked checkout and shows how to initialize its submodules | [docs](https://opencode.ai/docs/tools) |
| | Show running entries at the top of the side panel | Both chat types combine subagents and workers and sort active entries first, using the reported start time when available | Owner, 2026-12-20 |

From Claude Code (2026-12-20), also only candidates: after an auto mode block, ask "once, this session, always" instead of
only refusing; let one step of code run several tool calls (its Code Mode), which pays off for bulk MCP work only.

Where OpenCode does better at something we have: it keeps the full text of cut command output in a file;
turns off pagers, editors and git password prompts for commands; Read takes pictures and PDFs;
compaction keeps about 15,000 recent tokens word for word (touches E2); a dropped MCP server reconnects.

### What changed from the first roadmap

- **Added:** the browser (A6), ChatGPT sign-in (A7 to A9, with Responses pulled forward from M6),
  web search (L9), the gateway session header, the "Errors and fixes" field.
- **Changed:** compaction is Switch's own handover writer, not oi-kit's (E2); history import is a
  one-off converter, not a feature (E6); OpenCode stays the default and stays in the code until
  the owner says native tabs work as well or better (E7), so M5 no longer ends with the flip.
- **Moved:** sandboxing with auto mode went from parked to M6, started now (E11).
- **Gate dropped:** M2 started without waiting for the N9 numbers (E0).

## 2. Where this was read

| | Where | Finding |
|---|---|---|
| R | `B/opencode_chat/types.rs` `Command` | What the pane can ask for today: `Send`, `Handover`, `SendCommitRevert`, `Adopt`, `Resend`, `TakeBack`, `Stop`, `SendNow`, `Earlier`, `Agent`, `Model`, `Permission` (with a reject message), `FormReply`, `FormCancel`, `ListSessions`, `CheckSession`, `ViewChild`, `Slash`, `Compact`, `RevertStage`, `RevertClear`, `RefreshDiff`, `RefreshMcp`, the two Magic Context commands, `StartServer`, `RetryHistory`. This is the parity list. |
| R | `types.rs` `Status`, `B/opencode_chat/panels.rs` `PanelSnapshot` | What the pane can show: models with `variants` and `images`, agents, commands, `CompactionState` with a preview, `RevertInfo`, `outgoing`, `asks`, and panels for shells, workers, children, context and cost, MCP, to-dos, diff, Magic Context. |
| R | `types.rs` `FormAsk`, `FieldKind` | Forms are Text, One, Many, YesNo. `PermissionAsk` and `FormAsk` carry `subagent`. |
| R | `B/view/opencode/slash.rs` | Client slash actions: Compact, Undo, Redo, Model, Agent, Sessions, Terminal. The rest are server commands. |
| R | `docs/OPENCODE-CHAT.md` | Sending rules (decisions 4 to 7), the Agents tab (64 descendants, model and effort per child), Shells (512 calls, background jobs), workers cards, notifications, Sessions and Ctrl+K, Chat ⇄ Terminal. |
| R | `B/opencode_chat/session/worker_runs.rs`, `B/bridge_folders.rs`, `C/bridge/folders.rs` | A worker job is found from a `cliworkers` run call's answer and its state file. The folders come from config kinds `OpenCode`, `Claude`, `Project`. |
| R | `docs/WORKERS-CLI.md` item 6 | The update gate checks the bridge binary that OpenCode's config registers. A native MCP config needs the same check. |
| R | `B/opencode_chat/magic_context.rs`, `docs/research/magic-context/README.md` | Magic Context is an OpenCode plugin with its own loopback RPC. Switch only reads its sidebar. The research's six handover suggestions do not need the plugin. |
| R | `docs/DESIGN.md` (handover, search by meaning) | OpenCode is also the optional summary writer and search model, through `opencode run`. |
| R | `B/opencode_status.rs` | Settings › OpenCode: CLI status, service restart, Config Studio. |
| R | Goose `crates/oi-kit-agent/src` and its README | Present: `steer.rs` (`SteerOperation`), `subagent.rs` (`SubagentRunner`, `SubagentOperation`), `compaction/`, `slash_command.rs`, `command.rs`, `skills/`, `mcp/` (stdio and streamable HTTP, host trait, tool schema normalizing), `extension.rs`. |
| R | Codex `codex-rs/shell-command/src/command_safety/`, `parse_command.rs` | Dangerous-command checks for bash and PowerShell, with tree-sitter parsers. Apache-2.0, `NOTICE` at the root. |
| R | Codex tree | `execpolicy`, `windows-sandbox-rs` (with an elevated setup program), `git-utils` exist. Listed only, not read. |

Sizes, for the removal in M6: `B/opencode_chat` is about 34,000 lines, `B/view/opencode` about
25,000 (the pane, which stays), the tab and status files about 4,000.

## 3. OpenCode's features in Switch, one by one

**Build** = written here. **Borrow** = taken from the named source. **Skip** = not done, with what
stands in. Order is the item id in section 4.

### Sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Sessions list rows, `title:` and `in:` search, Ctrl+K | **Build.** An index over `<data folder>/native/`, read off the window thread. A "Native" badge. Reuses the Sessions switch and open path of the OpenCode rows. | 3 | S1 |
| Session titles | **Build.** First prompt at once, then one tool-less request for a title. | 1 | S1 |
| Reopen after restart | M1 (N7). | | |
| `/sessions` picker in the chat | **Build.** `ListSessions` answered from the same index. | 1 | S2 |
| Parent and child links, children out of Sessions | **Build** with subagents: a child file names its parent. | in A1 | A1 |
| Earlier pages (`Earlier`, `has_earlier`) | **Build.** Load the tail first, page back through the file. | 1 | S6 |
| Verifying folder and project before opening, moved and deleted sessions on a server | **Skip. No sense:** the file is the session. A missing file or folder is one notice. | | |

### Sending

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Send while a turn runs (steer) | **Borrow** oi-kit `SteerOperation` (Apache-2.0): the message goes in between a tool result and the next model call. Through the owner's gateway it must go as `<system-reminder>` text beside the tool results; plain user text there ends the gateway's run and starts a fresh one. | 3 for the four rows | P4 |
| Queue, "Queued" until delivered | **Build** on the pane's `outgoing` states. Delivery is a record in the file. | | P4 |
| Take back | **Build.** Remove from the in-process queue, `PutBack` the text. No lost-reply cases. | | P4 |
| Stop and send now, held after Stop | **Build.** Cancel the step, start the next turn with what waits. After a plain Stop the queue is held and shows "Not sent", as decision 7 says. | | P4 |
| Uncertain sends, Resend, Adopt, the server reconciliation | **Skip. No sense** in one process. The unsent text is still saved with the tab's row. | | |
| Pictures in prompts | **Build.** Image parts for models that take them; `images` from the provider's model data. | 1.5 | P8 |

### Permissions, questions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Once, Reject | M1 (N4). | | |
| Reject with a reason | **Build.** The reason becomes the tool result's text. | 0.5 | P3 |
| Always, saved rules | **Build.** Rules per folder and global: command prefix for Bash, path glob for Write and Edit, server and tool for MCP. `PermissionAsk::save` names what Always would save. A Settings list to remove them. | 3 | P1 |
| Knowing a dangerous command | **Borrow** Codex `command_safety` and `parse_command.rs` (Apache-2.0, copied with headers as in the plan). A saved rule never covers a command these call dangerous, or one they cannot parse. Brings tree-sitter (C). | 3 | P2 |
| Asks from subagents | **Build** with subagents: the ask carries `subagent`, the answer goes to the child. | in A1 | A1 |
| Questions and forms | **Build.** A tool named `AskUserQuestion` mapped to `FormAsk` (Text, One, Many, YesNo). | 2 | P5 |
| Forms the pane cannot show, sign-in forms | **Skip.** Our own tool only makes the four kinds. | | |

### Changes to files

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Revert and redo with diffs (`RevertStage`, `RevertClear`, `SendCommitRevert`) | **Build.** Before-images of every file Write and Edit touch, kept per turn beside the session. Staging hides the messages and restores the files; Redo puts both back; a new prompt commits. A record in the file marks the boundary (history stays append-only). Decision E1. | 5 | S3 |
| Per-turn diff in Files | **Build** from the same before-images. | 1.5 | S4 |
| Diff cards on Write and Edit | M1. | | |

### Long sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Compaction, `/compact` | **Build on Switch's handover writer** (owner, E2): the summary is written by the handover writer in Settings, with the "Errors and fixes" field borrowed from oi-kit's compaction. The session keeps its file, title and undo history. | 4 | L1 |
| Context and cost panel | **Build.** Tokens from `usage`. Cost only when the catalogue has prices (E9). Children added in A1. | 1 | P9 |
| Magic Context sidebar and plugin | **Skip. No sense:** it is an OpenCode plugin. The panel is hidden. **Instead:** compaction (L1), and the research's handover suggestions 3 and 4, which improve every handover and belong on `docs/TODO.md`, not here. | | |

### Agents and tools

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Subagents, Agents tab, reading a child, nested agents | **Borrow** oi-kit `SubagentOperation` / `SubagentRunner` for running and delivering results. **Build** the `Task` tool, child session files, the mapping to `PanelSnapshot::children` and `ViewChild`. | 6 | A1 |
| Model and effort per subagent | **Build.** From the agent's definition, else the parent's. Shown as today. | in A2 | A2 |
| Agent picker | **Build.** Agent definitions as Markdown files with front matter (E4): prompt, tools, model, effort. Two built in: build, and plan (no Write, Edit, Bash). | 2.5 | A2 |
| Model picker with variants | **Build** on oi-kit's providers. Several endpoint profiles, each with a key. Models from the endpoint's `/models`, else typed. Variants are reasoning effort levels where the model has them. | 4 | P7 |
| Slash commands | **Build.** Client ones as today (compact, undo, redo, model, agent, sessions). Custom ones from Markdown files (E4). oi-kit's `SlashCommandOperation` is not needed: the pane dispatches. | 1.5 | S2 |
| To-dos, Tasks panel | **Build.** `TodoWrite` under Claude Code's shape; the panel projection exists. | 1 | P6 |
| Background shells, Shells panel | **Build.** `run_in_background` on Bash, `BashOutput`, `KillShell`. The process is ours, so a shell's state is known, not inferred. Shells end with the tab. | 3.5 | S5 |
| MCP servers | **Borrow** oi-kit `mcp/` on `rmcp` (stdio and HTTP). **Build** the config (E5), asking before an MCP tool runs, and ending server process trees. | 5 | A3 |
| MCP status panel, refresh | **Build** the mapping to `McpLoadState`. A one-time import of the servers in OpenCode's config. | 2 | A4 |
| Workers bridge job cards | **Build.** `worker_runs.rs` already reads a direct `cliworkers_run` call; the script path goes away. A `Native` kind in `C/bridge/folders.rs`. The update gate (`WORKERS-CLI.md`, item 6) reads the native config too. | 3 | A5 |
| Web fetch | **Build.** One URL to text, size-capped, asks first. | 1.5 | L5 |
| Web search | **Build** (owner, E8): a `WebSearch` tool over a list of search providers in Settings (kind, base URL, an optional key in the credential store, one default). SearXNG first (its JSON API; `search.formats` in its `settings.yml` must include `json`), with room for Brave, Tavily or Exa. No extra process per tab. Search MCP servers still work beside it. | 2 | L9 |
| Skills | **Borrow** oi-kit `skills/` (discovery, arguments). **Build** the tool that loads one. | 2 | L6 |
| Code Mode (`execute`, inner calls, script jobs) | **Skip. No sense:** it needs a JavaScript runtime inside the agent, which is the memory this work removes. **Instead:** direct tools, several calls in one reply. | | |
| OpenCode plugins | **Skip.** No plugin API. **Instead:** MCP servers, skills, custom commands, agent files. | | |
| OpenCode config, Config Studio, Settings › OpenCode | **Skip** for native tabs. Settings › Native agent holds providers, rules, MCP. The OpenCode page stays while OpenCode tabs exist. | | |
| Other model providers | **Build** (owner, E14): all that oi-kit brings, from its own definitions and clients, by API key or token. | 3 | P11 |
| Provider logins | **Skip.** API keys only (plan, D4). No subscription login of any vendor but ChatGPT's own (A7 to A9). | | |
| Language servers OpenCode starts | **Skip.** Switch shows nothing of them, and they cost memory. | | |

### The tab

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Notifications, "Waiting for you", marks kept over a restart | **Build** on `B/attention.rs` as the OpenCode chat does: asks, turn end, failure. | 1 | P10 |
| Chat ⇄ Terminal on the same session | **Skip. No sense:** there is no terminal program. A plain shell split stays possible. | | |
| Start server, `service.json`, version gate, replace warning, reconnect, gapped streams | **Skip. No sense:** no server. | | |
| Two clients on one session | **Skip.** One Switch process owns a session file (a lock file). | | |
| Handover out of a native tab | M1 (N8). | | |
| Handover into a native tab | **Build.** "In native agent" beside "In OpenCode" in the handover preview, through `Command::Handover`. | 2 | L2 |
| Summary writer and search-by-meaning model | **Build.** The native provider as a third choice beside Haiku and OpenCode, under the same consent and data rules. | 2 | L3 |
| Existing OpenCode history | **No feature** (owner, E6): a one-off conversion for the owner instead, the example `crates/agent/examples/convert_opencode`, run once on his PC through OpenCode's server: a dry run by default, `--write` to write. | 1 | L4 |

## 4. Milestones

One item per branch, merged when CI is green on the three systems, released only on the owner's
word after the Fable review, as `docs/TODO.md` says. Each milestone ends with a release the owner
can use. Items inside a milestone are in order.

### M2. A tab to leave working (18 to 21 days)

| | Item | Days |
|---|---|---|
| P1 | Saved rules and Always (done: Always saves a command's start or a folder's files per folder; the tab menu's switch for edits; Settings lists and removes them) | 3 |
| P2 | Codex command safety behind the rules (done: `crates/agent/src/command_safety`, Codex 8aedba0c) | 3 |
| P3 | Reject with a reason (done: the reason is the call's result) | 0.5 |
| P4 | Steer, queue, Take back, Stop and send now (done: steered after a step's results; Take back until it goes in) | 3 |
| P5 | Question forms (done: `AskUserQuestion` as a form; answers are its result) | 2 |
| P6 | To-dos and Tasks (done: `TodoWrite`, the Tasks panel shows its newest list) | 1 |
| P7 | Provider profiles, model picker, effort variants (done: every endpoint's models in the picker with the effort levels the gateway lists; a pick reopens the session on the new model once the turn is over) | 4 |
| P8 | Pictures in prompts (done: Attach and paste in a native tab; kept in the history as Claude Code writes them) | 1.5 |
| P9 | Context and cost panel (done: the step's tokens, and the cost as an estimate from oi-kit's catalogue prices, or "unknown" when it has none, E9 as the owner chose) | 1 |
| P10 | Notifications (done: questions and turn ends mark the tab; seen marks kept over a restart, and a closed tab's questions ask again) | 1 |

- **Ends when** the owner gives a native tab a job, allows `cargo` once with Always, walks away, and
  is called back only for a real question.
- P2 before any rule can let Bash run unasked. Until P2 lands, Always is offered for Write and Edit
  only.
- P7 needs recorded streams for each provider added (plan, N1). Count one day per provider past
  the first two; they are in the range.
- The `--native-agent` flag (plan, D9) comes off at the end of M2: the tab is in the menu, marked
  experimental. Done: the menu and the palette show it, Settings shows its page, and the flag is
  still accepted and does nothing.

### M3. Sessions and undo (16 to 19 days)

| | Item | Days |
|---|---|---|
| S1 | Sessions list, search, Ctrl+K, titles | 4 |
| S2 | `/sessions` picker, slash menu, custom commands | 2.5 |
| S3 | Revert and redo | 5 |
| S4 | Files: the turn's diff | 1.5 |
| S5 | Background shells and the Shells panel | 3.5 |
| S6 | Earlier pages for long histories | 1 |

- **Ends when** the owner finds last week's native session from Ctrl+K, reopens it, and undoes a
  turn he did not like, with its files.
- **S1 done:** native sessions are rows of the Sessions list with a "Native" badge, found by
  `title:` and `in:` and in Ctrl+K, and open into a native tab on the endpoint that has their model.
  After the first finished turn the model names the session in one request with no tools; the title
  is saved as Claude Code's `ai-title` record, so a rename still comes first.
- **S2 so far:** `/sessions` and `/model` work in a native tab (the status names the built-in
  commands a chat answers; the rest go to the model as text). The picker lists the folder's saved
  native sessions; a choice opens in its own tab, and a new session keeps the tab's endpoint, model
  and edits switch. Custom commands wait on E4.
- **S6 done:** a native tab draws the last 40 prompts and what follows them; scrolling to the top
  adds 40 more (Earlier). The conversation stays whole in memory, since the model needs all of it.
- **S5 done:** Bash takes `run_in_background`, and `BashOutput` (new output since the last read,
  with a `filter`) and `KillShell` are tools. A shell keeps the newest 1 MB of its output, shows in
  the Shells panel while it runs and after, and ends with its session. Stop leaves it running, as
  Claude Code does. A shell has no Stop button in the panel yet.
- **E1 chosen:** copies of edited files (owner, 2026-12-19).
- **S3 done:** before Write or Edit first changes a file in a prompt's turn, the file as it was is
  kept in `<session>.undo/` beside the history. `/undo` and Undo on a prompt hide it and what
  follows and put the files back as they were before the earliest undone turn; a file the turn made
  is removed. A file changed since (by hand or a command) is left as it is and named. Redo puts back
  what the undo replaced, unless changed since, and works after a restart. The next prompt makes it
  final: the undone messages leave the conversation through a `replace` record. Changes made by
  commands are not undone, and the notice says so. Switch's own transcript reader does not read the
  `replace` record, so a list row's first prompt can still be an undone one.
- **S4 done:** the Files panel shows what the newest prompt's turn changed, from the files kept for
  undo against the files now, as unified patches. It is read at each turn's end, on Refresh, and
  after an undo or redo. Changes made by commands are not in it.
- **S2 done:** custom commands come from Claude Code's folders (E4, owner 2026-12-19:
  `~/.claude/commands` and the project's `.claude/commands`, so the same files serve Claude tabs).
  A command is its file name; the project's hides the user's; a subfolder shows in its
  description. `description` and `argument-hint` are read from the front matter; `$ARGUMENTS` and
  `$1` to `$9` take what follows; a body with neither gets the arguments added at its end.
  Claude Code's `!` commands and `@` files stay text, since they would run or read without asking.
  The files are read when the tab opens and after each turn. Agents and skills use the same
  folders when M4 and M5 get to them.
- S3 is the item most able to lose work. Its tests come first: a file changed by hand between the
  turn and the undo is never overwritten without saying so; Redo after a restart; a file the turn
  created is removed, one it deleted comes back.
- From here the native tab can be the owner's daily tab. "Experimental" comes off.

### M4. Subagents, MCP, workers, browser, ChatGPT sign-in (24 to 29 days)

| | Item | Days |
|---|---|---|
| A1 | Subagents: Task tool, child sessions, Agents tab, asks from children | 6 |
| A2 | Agent files, agent picker, model and effort per agent | 2.5 |
| A3 | MCP client | 5 |
| A4 | MCP panel, settings, import from OpenCode's config | 2 |
| A5 | Workers bridge cards, folders, update gate | 3 |
| A6 | Browser: OpenCode Browse (MIT) as an MCP server, Chrome and Firefox | 2 to 3 |
| A7 | ChatGPT sign-in, step 1: confirm in OpenAI's own docs that it is open to Switch | 0.5 |
| A8 | ChatGPT sign-in, step 2: the Responses wire format (pulled forward from M6) | 2 to 3 |
| A9 | ChatGPT sign-in, step 3: the sign-in, token refresh in the credential store | 2 |

- **Ends when** a native tab starts two subagents on a cheaper model and a workers job, and all
  three show in the Agents tab with model, effort and state.
- A3 before A5: the bridge is an MCP server. A1 and A3 do not depend on each other and can swap.
- **A6, browser** (owner, 2026-12-19: a Chrome and Firefox extension is a must; wait for M4 rather
  than a stopgap). It is OpenCode Browse (github.com/anomalyco/browse, MIT), which his OpenCode
  config already runs as the `browse` MCP server: a stdio server any MCP client can use, with a
  Chrome extension and a Firefox WebExtension (beta, Firefox 140+) or Firefox's WebDriver BiDi.
  After A3: offer Browse in the MCP list, ask `browse mcp --tools plain` (a client not named
  opencode gets 3 tools otherwise), and count its tools in the fixed tool list. Windows: `browse.exe`
  is unsigned, so Smart App Control blocks it. Research:
  `/mnt/project-files/claude-switch/browser-extension-research.md` (not in the repository).
- **A7 to A9, ChatGPT sign-in** (owner, 2026-12-19: "Add it"). OpenAI's "Sign in with ChatGPT"
  would let a native tab use the owner's ChatGPT plan with no CLI and no gateway: an OAuth sign-in
  in the browser with a callback to a local port, a client registered on the fly for open-source
  and local tools, then requests to the public Responses API (`/v1/responses`, `store: false`,
  `stream: true`, the whole history each time). Rules as described: it runs on the user's own
  machine, keeps the tokens locally (the credential store, D4), charges nothing for the plan and
  serves only the user's own requests; ChatGPT's private backend is not to be called. Usage comes
  from the same pool as Codex, with a weekly cap per app. This came from two write-ups, not
  OpenAI's docs, and one says apps that are not partners wait on a list. **A7 checks that first,
  in OpenAI's own docs; if it is not open to Switch, A8 and A9 stop there and the owner hears why.**
  A8 builds the Responses format on oi-kit's Responses path (it was in M6: through the gateway it
  gains nothing, but a direct OpenAI endpoint needs it). A9 adds the endpoint kind "ChatGPT
  sign-in" in Settings › Native agent. This reverses the plan's "no provider logins" for this one,
  sanctioned route only. They come after A5, in order.
- **A1 done:** the Task tool starts a subagent: a child session on the tab's model, or another of
  the same endpoint that the call names (E10, owner 2026-12-19), with the tab's folder, rules and
  tools but no Task. The Task calls of one reply run at once, 4 unless `/subagents N` sets another
  number for the tab (1 to 16). A child's asks show in the tab with its title, with no Always.
  Stopping the tab stops its children. The Agents panel lists them with model and state, and a row
  opens the child's conversation. A child's history is `<session>.agents/<child>.jsonl`. Not yet:
  agent files and `subagent_type` beyond general-purpose (A2), a Settings default for the number.
- **A2 done (agent files):** Claude Code's agent files (E4), `~/.claude/agents` and the project's
  `.claude/agents`, the project's first. `name`, `description`, `tools`, `model` and `effort` are
  read; the Task tool lists them, and `subagent_type` picks one: its body joins the child's system
  prompt, its tools are the child's only ones, its model is an endpoint id or an alias (`haiku`
  finds the first id holding it; `inherit` or a name the endpoint lacks is the tab's model), and a
  `model` in the call comes first. An unknown name is refused with the list. Not built: an agent
  picker for the tab itself. Claude Code's agents are subagents, and picking one mid-conversation
  would change the system prompt, which restarts the gateway's kept process.
- A1 is where the history shape (plan, D3) is strained first. Check before starting how
  `C/transcript` reads Claude Code's sidechain records, and write children the same way.

### M5. Long sessions, in and out, retirement (17 to 21 days)

| | Item | Days |
|---|---|---|
| L1 | Compaction with preview | 4 |
| L2 | Handover into a native tab | 2 |
| L3 | Native provider as summary writer and search model | 2 |
| L4 | One-off conversion of the owner's OpenCode history (a script, not a feature) | 1 |
| L5 | Web fetch | 1.5 |
| L6 | Skills | 2 |
| L7 | Settings and docs; the default flip below is built only on the owner's word (E7) | 2 |
| L8 | Memory comparison run again, fixes from two weeks of use | 3 |
| L9 | Web search: providers in Settings, SearXNG first (E8) | 2 |

- **Ends at the retirement point** (section 5).
- L1 is built (owner, E2): `/compact` and "Compact this conversation" in the tab's menu, and
  the automatic point of Settings › Handovers, always a compaction in the same session. The summary is the
  handover writer's from Settings (OpenCode's model, then Claude), with the tab's own model only
  when neither can write it. At the point in Settings it lands at once. On a tab whose history is
  cached between turns (Claude and Codex through the gateway, ChatGPT signed in), an automatic one may land
  earlier, from half the point, but only once the tab has been idle for the wait of its endpoint in
  Settings › Native agent. That wait is each endpoint's own (`docs/NATIVE-AGENT.md`): unset, 55 minutes
  for Anthropic, 28 for OpenAI-compatible and 30 for OpenAI Responses, estimates set just before the
  gateway gives an idle conversation up. An offer is said at once. claude-workers #55 (closed by #56)
  has the gateway keep session conversations for the agent's cache life, 59 minutes; #54's Codex part
  (#57) does the same for Codex for 30.
- L8 repeats N9 with subagents and MCP servers running, since those are what grow.

### M6. After retirement, optional (10 to 13 days, not in the total)

- **A headless binary** on `crates/agent`, so claude-workers can use it as an engine (5 days here;
  the bridge's side is claude-workers' work).
- **Responses API**: moved to M4 as A8, for ChatGPT sign-in.
- **Removing the OpenCode chat backend** (`B/opencode_chat`, about 34,000 lines), only on the
  owner's word once native tabs work as well as OpenCode or better (E7; 3 days). The pane stays;
  it is the native tab's.
- **Sandboxing with an auto mode** (owner, E11; 8 to 12 days): commands run in a sandbox (Microsoft
  MXC ProcessContainer on Windows, with no setup; Landlock and seccomp
  on Linux; Seatbelt on macOS). The tab's folder is writable, and the network is off unless
  allowed. A per-tab **auto mode** on top runs commands without asking, but only inside the
  sandbox, as other harnesses do. Outside auto mode, asking and the saved rules work as now, and
  E3's "no allow-all for commands" still holds there.
- Native agents reuse finished handover parts. Claude tabs still write their handovers on demand.

## 5. The retirement point

**OpenCode stays as it is until the owner says native tabs work as well or better** (E7,
2026-12-19). Nothing below is built before his word. What he will weigh:

1. M2 to M5 are released and the owner has used native tabs daily.
2. The memory targets (D6) hold in L8's run.
3. His old OpenCode history is converted (L4, a one-off script).

What flipping the defaults would change, once he says so:

- The handover preview's main alternative button is **In native agent**. **In OpenCode** moves into
  the menu beside Codex.
- The ⋯ menu and palette list **New native agent tab…** first. **New OpenCode tab…** stays below.
- **Show OpenCode sessions** defaults to off for a new install. An existing setting is kept.
- The summary writer and search model default stays Haiku. Where the owner chose OpenCode, the
  choice is kept, and the native provider is offered.
- `docs/OPENCODE-CHAT.md` gets a first line saying it is no longer the default.

What does not change at that point: OpenCode tabs, chat and terminal, keep working for anyone who
has OpenCode. Nothing is removed until M6. Claude tabs are never touched by any of this.

Outside Switch: claude-workers can still run OpenCode as a worker engine. That is its own
decision, after M6's headless binary.

## 6. The skip list

| Skipped | Why | Instead |
|---|---|---|
| Code Mode | Needs a JavaScript runtime in the agent | Direct tools, parallel calls |
| Magic Context plugin and sidebar | An OpenCode plugin | Compaction; handover suggestions 3 and 4 on the TODO |
| OpenCode plugins | No plugin API of ours | MCP, skills, custom commands, agent files |
| OpenCode config and Config Studio | Not our config | Settings › Native agent; one-time MCP import |
| Provider logins | Subscription logins are not allowed to a third-party harness | API keys in the OS store; ChatGPT's own sign-in for local tools is A7 to A9 (owner, 2026-12-19), if OpenAI's docs confirm it is open |
| Chat ⇄ Terminal | No terminal program exists | A shell split |
| Server start, version gate, reconnect, uncertain sends, Resend, Adopt | No server | Nothing needed |
| Two clients on one session | One process owns the file | A lock file and a notice |
| Forms beyond the four kinds | Already cut for OpenCode | |
| Language servers | Never shown in Switch; memory | Bash runs the project's own checks |
| Web search | | Built in, over the owner's SearXNG (L9, E8) |
| Sandboxing | | In M6, with an auto mode (E11) |

## 7. Risks

1. **oi-kit is an alpha, and M2 to M5 lean on four more of its parts** (steer, subagents, MCP,
   compaction). Each pin move can break one. Keep the exact pin (D1), move it only between
   milestones, and keep every use behind `crates/agent` so one could be rewritten: steer and
   subagents are a few hundred lines each to replace; MCP on bare `rmcp` is about 3 more days;
   compaction about 4.
2. **Answer quality with non-Claude models.** Prompt and tool-description tuning has no end date
   and no line in the tables. Expect about a day in each milestone, on the owner's PC.
3. **Undo that loses work** (S3). Before-images miss what a Bash command changed. Say so on the
   revert card when the turn ran commands; never restore over a file that changed since.
4. **Rules that let the wrong command through** (P1, P2). PowerShell is harder to parse than bash.
   When the parser is unsure, ask.
5. **The history shape** (D3) was chosen for a flat conversation. Subagents, compaction and
   revert each add record kinds. Each must be skipped cleanly by an older Switch and by
   `Handover::read`. Tests on every new kind.
6. **Provider differences**: tool calls in pieces, parallel calls or not, reasoning fields,
   `max_tokens` names, prompt caching reset by compaction. One recorded fixture set per provider.
7. **Binary size and build time** grow again in M2 (tree-sitter) and M4 (MCP transports). Measure
   as in N0 at the end of each milestone, against the +8 MB limit.
8. **Two agent stacks** to maintain from M2 until M6's removal, about half a year at this pace.
9. **The estimate itself.** The ranges assume M1 lands near its 24 to 28 days. If M1 takes 35,
   scale the rest by the same factor before deciding to go on.

## 8. Decisions for the owner

| | Decision | Options | Suggested |
|---|---|---|---|
| E0 | Go on after M1 | (a) only if N9 meets D6; (b) regardless | **(a).** Memory is the reason for all of it. **Owner chose (b), 2026-12-19.** |
| E1 | How undo restores files | (a) before-images of files Write and Edit touched; (b) a shadow git snapshot of the folder per turn, as OpenCode does | **(a).** No git needed, small, exact for the tools. Its gap (Bash changes) is said on the card. Look at (b) only if the gap bites. **Owner chose this, 2026-12-19.** |
| E2 | Compaction of our own | (a) borrow oi-kit's in M5; (b) handover in place only | **Decide at the end of M4** from use. If asked now: **(a)**, since a compacted session keeps its file, title and undo history. **Owner chose compaction built fully on Switch's own handover writer, written by the handover writer in Settings, with oi-kit's strengths such as an "Errors and fixes" field (shared with Claude tabs), 2026-12-19.** |
| E3 | How far Always goes | (a) command prefixes and path globs, never a dangerous or unparsed command; (b) also a per-tab "allow everything in this folder" | **(a)**, plus one switch per tab: allow Write and Edit inside the tab's folder. No allow-all for commands. **Owner chose this, 2026-12-19.** |
| E4 | Where agents, commands and skills live | (a) Claude Code's folders (`.claude/agents`, `.claude/commands`, `.claude/skills`, user and project); (b) OpenCode's; (c) our own | **(a).** The owner's Claude tabs already use them, and the file shapes are close to what is needed. **Owner chose this, 2026-12-19.** |
| E5 | MCP config | (a) a global list in Switch's own config, plus the project's `.mcp.json` with approval per server; (b) read OpenCode's config live | **(a)**, with a one-time import from OpenCode's. A project file must never start a server unasked. **Owner chose this, 2026-12-19.** |
| E6 | Old OpenCode history | (a) one-off import through the running server; (b) leave it in OpenCode | **(a)**, read-only until continued, no syncing afterwards. Cut it if the owner has nothing there he wants. **Owner chose no feature: convert his history once for him, after the rest, 2026-12-19.** |
| E7 | What "retire" means | (a) flip defaults at M5, remove the chat backend in M6; (b) remove at M5; (c) flip only, keep forever | **(a).** The OpenCode terminal tab stays in any case; it is small. **Owner chose: leave OpenCode as it is until he is satisfied native tabs work as well or better; no default flip and no removal before his word, 2026-12-19.** |
| E8 | Web search | (a) none built in; (b) a built-in tool with a search key | **(a).** An MCP server covers it. **Owner will host SearXNG and asked for the best fit: (b), a built-in tool over a list of providers he can add to, SearXNG first (no extra process per tab), 2026-12-19.** |
| E9 | Cost shown | (a) tokens always, cost when oi-kit's catalogue has a price; (b) tokens only | **(a)**, marked as an estimate.  **Owner chose this, 2026-12-19.** |
| E10 | Subagents' defaults | model: the parent's or a set cheaper one; how many at once | **The parent's model, at most 4 at once**, both in Settings. **Owner chose: the tab's model by default, 4 at once changeable from the chat, and a call or agent file may name a higher or lower model, 2026-12-19.** |
| E11 | Sandboxing | (a) parked; (b) in M6 | **(a).** Come back to it if rules and asking prove too noisy or too weak. **Owner chose (b), with an auto mode that runs commands without asking inside the sandbox, 2026-12-19.** |
| E12 | Milestone order | as written, or M4 before M3 if workers and subagents matter more than undo | **As written.** M3 makes it a daily tab; M4 is larger and riskier. **Owner chose this, 2026-12-19.** |
| E14 | Other model providers | (a) custom endpoints only; (b) presets for the known ones; (c) all that oi-kit brings | **Owner chose (c), 2026-12-20:** "Other providers in the kit - add them all. presets are useful, so are other providers even if most are just openai api." Live voice (not a chat) and `local_inference` (a large native build) are left out. |
| E13 | Instructions and skills without Claude | (a) only Claude Code's files; (b) Switch's own, with Claude's as the fallback | **Owner chose (b), 2026-12-20, as an exception to the freeze on new features.** A global `AGENTS.md` and a `skills` folder in Switch's settings folder, and a project's `.agents/skills`. Project instructions go up to 64 KiB, the global file has 32 KiB of its own. The tab says what was cut, and files over 16 KiB are pointed out to the user and the agent, since they grow unnoticed. The review of #170 (2026-12-20): a project's file is read where it really is and is not sent when it leads out of the project or to a private file; the files chosen in Settings may be links. |

## 9. Not checked

- Nothing was compiled or run. Every day count is an estimate from reading.
- oi-kit's `steer.rs`, `subagent.rs`, `compaction/`, `skills/` and `mcp/` were read at their
  module comments, public types and the README, not line by line. The README says the extension
  manager "still lives in Goose", while `mcp/mod.rs` at the same commit describes a runtime with
  slots, leases and transports. Which is current decides whether A3 is 5 days or 8.
- Whether oi-kit's subagent step fits nested agents and asks from a child was not traced.
- Codex's `command_safety` was listed and its file names read; its dependencies on other Codex
  crates were not followed. `execpolicy`, `windows-sandbox-rs` and `git-utils` were not read.
- How `C/transcript` and `Handover::read` treat Claude Code's sidechain, compaction and rewind
  records was not read. A1, L1 and S3 each start by reading it.
- OpenCode's own feature list was taken from this repository only (what Switch uses), not from
  OpenCode's source or documentation. Features Switch never shows are not in section 3.
- Whether OpenCode's server API returns enough of an old session to import it whole (L4), and
  whether tool results survive, was not recorded.
- Which pane controls need a native answer beyond those named in `Command` and `Status` (N7 traces
  them for M1).
- Whether endpoints the owner uses list models at `/models` and report reasoning effort levels.


The comparison with OpenCode 2.6's Rust desktop app and the code to borrow are in `OPENCODE-BORROW.md`.

**The test is real work** (owner, 2026-12-20): the development of Switch itself goes on in a native tab of the test
build. What that needs, to be checked before the move:

- a handover from the Claude tab into a native tab ("In native agent"), Claude and GPT through the gateway;
- the claude-workers bridge, with jobs of up to 4 hours: started, messaged, cancelled, and the agent woken by their
  answers (a call to an MCP server ends after 10 minutes today);
- subagents on another model, skills, the global and project instructions;
- the owner's standing rules for Switch: they are in Claude Code's memory folder, which native tabs do not read, so
  they go into this repository's `AGENTS.md`;
- the test build in a folder of its own, so that building Switch never replaces or ends the running one;
- the way back: the session handed over to a Claude tab if the test build fails.

### After native tabs are stable on Windows

| | Item | State |
|---|---|---|
| | Linux and macOS: auto mode's sandbox moves from our own Landlock, seccomp and `sandbox-exec` rules to MXC (bubblewrap, Seatbelt), so all three systems use one borrowed sandbox | not started |

It needs MXC proven on Windows first, without telemetry. To settle then: on Linux bubblewrap may have
to be installed, and some distributions restrict the user namespaces it needs; where it cannot run,
auto mode is not offered and commands ask. The current sandbox stays until then.

### Candidates from OpenCode

All agreed by the owner on 2026-12-20 and being built (M6 above). Read on 2026-12-20 from the docs, releases
and issues of OpenCode 2.6.5 (CLI and desktop), not by running it. "Missing" is from reading our code.

| | Candidate | Today in native tabs | Source |
|---|---|---|---|
| 2 | Goals, with a separate reviewer that says when the goal is met | Only in Claude tabs | [#59437](https://github.com/anomalyco/opencode/pull/59437) |
| 3 | Continue a subagent with its context; optionally in the background (blocking stays the default) | Task blocks and is one-shot | [#64073](https://github.com/anomalyco/opencode/issues/64073) |
| 4 | `/btw`: a side question that is not added to the conversation | Native tabs use the effective model context in a tool-free request, disclose trimming and token usage, and cancel the request on tab close | [docs](https://opencode.ai/docs/cli/tui) |
| 5 | Continue after a usage limit | The tab says the account is out of usage. Needs the reset time from the gateway | [#43126](https://github.com/anomalyco/opencode/issues/43126) |
| 6 | Comment on lines of a diff | Select lines in the current diff and add comments to the message draft | [#64410](https://github.com/anomalyco/opencode/pull/64410) |
| 7 | `@` file picker in the message box | Native tabs complete relative paths with ignore rules and a bounded background scan | [docs](https://opencode.ai/docs/cli/tui) |
| 8 | Fork from an earlier prompt | A new tab replays the journal up to the prompt and opens it as a draft, with its own live jobs and permission switches off | [2.6.0](https://github.com/anomalyco/opencode/releases/tag/v2.6.0) |
| 9 | Start a tab in a new worktree | The native tab menu creates a linked checkout and shows how to initialize its submodules | [docs](https://opencode.ai/docs/tools) |
| | Show running entries at the top of the side panel | Both chat types combine subagents and workers and sort active entries first, using the reported start time when available | Owner, 2026-12-20 |

From Claude Code (2026-12-20), also only candidates: after an auto mode block, ask "once, this session, always" instead of
only refusing; let one step of code run several tool calls (its Code Mode), which pays off for bulk MCP work only.

Where OpenCode does better at something we have: it keeps the full text of cut command output in a file;
turns off pagers, editors and git password prompts for commands; Read takes pictures and PDFs;
compaction keeps about 15,000 recent tokens word for word (touches E2); a dropped MCP server reconnects.

### What changed from the first roadmap

- **Added:** the browser (A6), ChatGPT sign-in (A7 to A9, with Responses pulled forward from M6),
  web search (L9), the gateway session header, the "Errors and fixes" field.
- **Changed:** compaction is Switch's own handover writer, not oi-kit's (E2); history import is a
  one-off converter, not a feature (E6); OpenCode stays the default and stays in the code until
  the owner says native tabs work as well or better (E7), so M5 no longer ends with the flip.
- **Moved:** sandboxing with auto mode went from parked to M6, started now (E11).
- **Gate dropped:** M2 started without waiting for the N9 numbers (E0).

## 2. Where this was read

| | Where | Finding |
|---|---|---|
| R | `B/opencode_chat/types.rs` `Command` | What the pane can ask for today: `Send`, `Handover`, `SendCommitRevert`, `Adopt`, `Resend`, `TakeBack`, `Stop`, `SendNow`, `Earlier`, `Agent`, `Model`, `Permission` (with a reject message), `FormReply`, `FormCancel`, `ListSessions`, `CheckSession`, `ViewChild`, `Slash`, `Compact`, `RevertStage`, `RevertClear`, `RefreshDiff`, `RefreshMcp`, the two Magic Context commands, `StartServer`, `RetryHistory`. This is the parity list. |
| R | `types.rs` `Status`, `B/opencode_chat/panels.rs` `PanelSnapshot` | What the pane can show: models with `variants` and `images`, agents, commands, `CompactionState` with a preview, `RevertInfo`, `outgoing`, `asks`, and panels for shells, workers, children, context and cost, MCP, to-dos, diff, Magic Context. |
| R | `types.rs` `FormAsk`, `FieldKind` | Forms are Text, One, Many, YesNo. `PermissionAsk` and `FormAsk` carry `subagent`. |
| R | `B/view/opencode/slash.rs` | Client slash actions: Compact, Undo, Redo, Model, Agent, Sessions, Terminal. The rest are server commands. |
| R | `docs/OPENCODE-CHAT.md` | Sending rules (decisions 4 to 7), the Agents tab (64 descendants, model and effort per child), Shells (512 calls, background jobs), workers cards, notifications, Sessions and Ctrl+K, Chat ⇄ Terminal. |
| R | `B/opencode_chat/session/worker_runs.rs`, `B/bridge_folders.rs`, `C/bridge/folders.rs` | A worker job is found from a `cliworkers` run call's answer and its state file. The folders come from config kinds `OpenCode`, `Claude`, `Project`. |
| R | `docs/WORKERS-CLI.md` item 6 | The update gate checks the bridge binary that OpenCode's config registers. A native MCP config needs the same check. |
| R | `B/opencode_chat/magic_context.rs`, `docs/research/magic-context/README.md` | Magic Context is an OpenCode plugin with its own loopback RPC. Switch only reads its sidebar. The research's six handover suggestions do not need the plugin. |
| R | `docs/DESIGN.md` (handover, search by meaning) | OpenCode is also the optional summary writer and search model, through `opencode run`. |
| R | `B/opencode_status.rs` | Settings › OpenCode: CLI status, service restart, Config Studio. |
| R | Goose `crates/oi-kit-agent/src` and its README | Present: `steer.rs` (`SteerOperation`), `subagent.rs` (`SubagentRunner`, `SubagentOperation`), `compaction/`, `slash_command.rs`, `command.rs`, `skills/`, `mcp/` (stdio and streamable HTTP, host trait, tool schema normalizing), `extension.rs`. |
| R | Codex `codex-rs/shell-command/src/command_safety/`, `parse_command.rs` | Dangerous-command checks for bash and PowerShell, with tree-sitter parsers. Apache-2.0, `NOTICE` at the root. |
| R | Codex tree | `execpolicy`, `windows-sandbox-rs` (with an elevated setup program), `git-utils` exist. Listed only, not read. |

Sizes, for the removal in M6: `B/opencode_chat` is about 34,000 lines, `B/view/opencode` about
25,000 (the pane, which stays), the tab and status files about 4,000.

## 3. OpenCode's features in Switch, one by one

**Build** = written here. **Borrow** = taken from the named source. **Skip** = not done, with what
stands in. Order is the item id in section 4.

### Sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Sessions list rows, `title:` and `in:` search, Ctrl+K | **Build.** An index over `<data folder>/native/`, read off the window thread. A "Native" badge. Reuses the Sessions switch and open path of the OpenCode rows. | 3 | S1 |
| Session titles | **Build.** First prompt at once, then one tool-less request for a title. | 1 | S1 |
| Reopen after restart | M1 (N7). | | |
| `/sessions` picker in the chat | **Build.** `ListSessions` answered from the same index. | 1 | S2 |
| Parent and child links, children out of Sessions | **Build** with subagents: a child file names its parent. | in A1 | A1 |
| Earlier pages (`Earlier`, `has_earlier`) | **Build.** Load the tail first, page back through the file. | 1 | S6 |
| Verifying folder and project before opening, moved and deleted sessions on a server | **Skip. No sense:** the file is the session. A missing file or folder is one notice. | | |

### Sending

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Send while a turn runs (steer) | **Borrow** oi-kit `SteerOperation` (Apache-2.0): the message goes in between a tool result and the next model call. Through the owner's gateway it must go as `<system-reminder>` text beside the tool results; plain user text there ends the gateway's run and starts a fresh one. | 3 for the four rows | P4 |
| Queue, "Queued" until delivered | **Build** on the pane's `outgoing` states. Delivery is a record in the file. | | P4 |
| Take back | **Build.** Remove from the in-process queue, `PutBack` the text. No lost-reply cases. | | P4 |
| Stop and send now, held after Stop | **Build.** Cancel the step, start the next turn with what waits. After a plain Stop the queue is held and shows "Not sent", as decision 7 says. | | P4 |
| Uncertain sends, Resend, Adopt, the server reconciliation | **Skip. No sense** in one process. The unsent text is still saved with the tab's row. | | |
| Pictures in prompts | **Build.** Image parts for models that take them; `images` from the provider's model data. | 1.5 | P8 |

### Permissions, questions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Once, Reject | M1 (N4). | | |
| Reject with a reason | **Build.** The reason becomes the tool result's text. | 0.5 | P3 |
| Always, saved rules | **Build.** Rules per folder and global: command prefix for Bash, path glob for Write and Edit, server and tool for MCP. `PermissionAsk::save` names what Always would save. A Settings list to remove them. | 3 | P1 |
| Knowing a dangerous command | **Borrow** Codex `command_safety` and `parse_command.rs` (Apache-2.0, copied with headers as in the plan). A saved rule never covers a command these call dangerous, or one they cannot parse. Brings tree-sitter (C). | 3 | P2 |
| Asks from subagents | **Build** with subagents: the ask carries `subagent`, the answer goes to the child. | in A1 | A1 |
| Questions and forms | **Build.** A tool named `AskUserQuestion` mapped to `FormAsk` (Text, One, Many, YesNo). | 2 | P5 |
| Forms the pane cannot show, sign-in forms | **Skip.** Our own tool only makes the four kinds. | | |

### Changes to files

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Revert and redo with diffs (`RevertStage`, `RevertClear`, `SendCommitRevert`) | **Build.** Before-images of every file Write and Edit touch, kept per turn beside the session. Staging hides the messages and restores the files; Redo puts both back; a new prompt commits. A record in the file marks the boundary (history stays append-only). Decision E1. | 5 | S3 |
| Per-turn diff in Files | **Build** from the same before-images. | 1.5 | S4 |
| Diff cards on Write and Edit | M1. | | |

### Long sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Compaction, `/compact` | **Build on Switch's handover writer** (owner, E2): the summary is written by the handover writer in Settings, with the "Errors and fixes" field borrowed from oi-kit's compaction. The session keeps its file, title and undo history. | 4 | L1 |
| Context and cost panel | **Build.** Tokens from `usage`. Cost only when the catalogue has prices (E9). Children added in A1. | 1 | P9 |
| Magic Context sidebar and plugin | **Skip. No sense:** it is an OpenCode plugin. The panel is hidden. **Instead:** compaction (L1), and the research's handover suggestions 3 and 4, which improve every handover and belong on `docs/TODO.md`, not here. | | |

### Agents and tools

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Subagents, Agents tab, reading a child, nested agents | **Borrow** oi-kit `SubagentOperation` / `SubagentRunner` for running and delivering results. **Build** the `Task` tool, child session files, the mapping to `PanelSnapshot::children` and `ViewChild`. | 6 | A1 |
| Model and effort per subagent | **Build.** From the agent's definition, else the parent's. Shown as today. | in A2 | A2 |
| Agent picker | **Build.** Agent definitions as Markdown files with front matter (E4): prompt, tools, model, effort. Two built in: build, and plan (no Write, Edit, Bash). | 2.5 | A2 |
| Model picker with variants | **Build** on oi-kit's providers. Several endpoint profiles, each with a key. Models from the endpoint's `/models`, else typed. Variants are reasoning effort levels where the model has them. | 4 | P7 |
| Slash commands | **Build.** Client ones as today (compact, undo, redo, model, agent, sessions). Custom ones from Markdown files (E4). oi-kit's `SlashCommandOperation` is not needed: the pane dispatches. | 1.5 | S2 |
| To-dos, Tasks panel | **Build.** `TodoWrite` under Claude Code's shape; the panel projection exists. | 1 | P6 |
| Background shells, Shells panel | **Build.** `run_in_background` on Bash, `BashOutput`, `KillShell`. The process is ours, so a shell's state is known, not inferred. Shells end with the tab. | 3.5 | S5 |
| MCP servers | **Borrow** oi-kit `mcp/` on `rmcp` (stdio and HTTP). **Build** the config (E5), asking before an MCP tool runs, and ending server process trees. | 5 | A3 |
| MCP status panel, refresh | **Build** the mapping to `McpLoadState`. A one-time import of the servers in OpenCode's config. | 2 | A4 |
| Workers bridge job cards | **Build.** `worker_runs.rs` already reads a direct `cliworkers_run` call; the script path goes away. A `Native` kind in `C/bridge/folders.rs`. The update gate (`WORKERS-CLI.md`, item 6) reads the native config too. | 3 | A5 |
| Web fetch | **Build.** One URL to text, size-capped, asks first. | 1.5 | L5 |
| Web search | **Build** (owner, E8): a `WebSearch` tool over a list of search providers in Settings (kind, base URL, an optional key in the credential store, one default). SearXNG first (its JSON API; `search.formats` in its `settings.yml` must include `json`), with room for Brave, Tavily or Exa. No extra process per tab. Search MCP servers still work beside it. | 2 | L9 |
| Skills | **Borrow** oi-kit `skills/` (discovery, arguments). **Build** the tool that loads one. | 2 | L6 |
| Code Mode (`execute`, inner calls, script jobs) | **Skip. No sense:** it needs a JavaScript runtime inside the agent, which is the memory this work removes. **Instead:** direct tools, several calls in one reply. | | |
| OpenCode plugins | **Skip.** No plugin API. **Instead:** MCP servers, skills, custom commands, agent files. | | |
| OpenCode config, Config Studio, Settings › OpenCode | **Skip** for native tabs. Settings › Native agent holds providers, rules, MCP. The OpenCode page stays while OpenCode tabs exist. | | |
| Other model providers | **Build** (owner, E14): all that oi-kit brings, from its own definitions and clients, by API key or token. | 3 | P11 |
| Provider logins | **Skip.** API keys only (plan, D4). No subscription login of any vendor but ChatGPT's own (A7 to A9). | | |
| Language servers OpenCode starts | **Skip.** Switch shows nothing of them, and they cost memory. | | |

### The tab

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Notifications, "Waiting for you", marks kept over a restart | **Build** on `B/attention.rs` as the OpenCode chat does: asks, turn end, failure. | 1 | P10 |
| Chat ⇄ Terminal on the same session | **Skip. No sense:** there is no terminal program. A plain shell split stays possible. | | |
| Start server, `service.json`, version gate, replace warning, reconnect, gapped streams | **Skip. No sense:** no server. | | |
| Two clients on one session | **Skip.** One Switch process owns a session file (a lock file). | | |
| Handover out of a native tab | M1 (N8). | | |
| Handover into a native tab | **Build.** "In native agent" beside "In OpenCode" in the handover preview, through `Command::Handover`. | 2 | L2 |
| Summary writer and search-by-meaning model | **Build.** The native provider as a third choice beside Haiku and OpenCode, under the same consent and data rules. | 2 | L3 |
| Existing OpenCode history | **No feature** (owner, E6): a one-off conversion for the owner instead, the example `crates/agent/examples/convert_opencode`, run once on his PC through OpenCode's server: a dry run by default, `--write` to write. | 1 | L4 |

## 4. Milestones

One item per branch, merged when CI is green on the three systems, released only on the owner's
word after the Fable review, as `docs/TODO.md` says. Each milestone ends with a release the owner
can use. Items inside a milestone are in order.

### M2. A tab to leave working (18 to 21 days)

| | Item | Days |
|---|---|---|
| P1 | Saved rules and Always (done: Always saves a command's start or a folder's files per folder; the tab menu's switch for edits; Settings lists and removes them) | 3 |
| P2 | Codex command safety behind the rules (done: `crates/agent/src/command_safety`, Codex 8aedba0c) | 3 |
| P3 | Reject with a reason (done: the reason is the call's result) | 0.5 |
| P4 | Steer, queue, Take back, Stop and send now (done: steered after a step's results; Take back until it goes in) | 3 |
| P5 | Question forms (done: `AskUserQuestion` as a form; answers are its result) | 2 |
| P6 | To-dos and Tasks (done: `TodoWrite`, the Tasks panel shows its newest list) | 1 |
| P7 | Provider profiles, model picker, effort variants (done: every endpoint's models in the picker with the effort levels the gateway lists; a pick reopens the session on the new model once the turn is over) | 4 |
| P8 | Pictures in prompts (done: Attach and paste in a native tab; kept in the history as Claude Code writes them) | 1.5 |
| P9 | Context and cost panel (done: the step's tokens, and the cost as an estimate from oi-kit's catalogue prices, or "unknown" when it has none, E9 as the owner chose) | 1 |
| P10 | Notifications (done: questions and turn ends mark the tab; seen marks kept over a restart, and a closed tab's questions ask again) | 1 |

- **Ends when** the owner gives a native tab a job, allows `cargo` once with Always, walks away, and
  is called back only for a real question.
- P2 before any rule can let Bash run unasked. Until P2 lands, Always is offered for Write and Edit
  only.
- P7 needs recorded streams for each provider added (plan, N1). Count one day per provider past
  the first two; they are in the range.
- The `--native-agent` flag (plan, D9) comes off at the end of M2: the tab is in the menu, marked
  experimental. Done: the menu and the palette show it, Settings shows its page, and the flag is
  still accepted and does nothing.

### M3. Sessions and undo (16 to 19 days)

| | Item | Days |
|---|---|---|
| S1 | Sessions list, search, Ctrl+K, titles | 4 |
| S2 | `/sessions` picker, slash menu, custom commands | 2.5 |
| S3 | Revert and redo | 5 |
| S4 | Files: the turn's diff | 1.5 |
| S5 | Background shells and the Shells panel | 3.5 |
| S6 | Earlier pages for long histories | 1 |

- **Ends when** the owner finds last week's native session from Ctrl+K, reopens it, and undoes a
  turn he did not like, with its files.
- **S1 done:** native sessions are rows of the Sessions list with a "Native" badge, found by
  `title:` and `in:` and in Ctrl+K, and open into a native tab on the endpoint that has their model.
  After the first finished turn the model names the session in one request with no tools; the title
  is saved as Claude Code's `ai-title` record, so a rename still comes first.
- **S2 so far:** `/sessions` and `/model` work in a native tab (the status names the built-in
  commands a chat answers; the rest go to the model as text). The picker lists the folder's saved
  native sessions; a choice opens in its own tab, and a new session keeps the tab's endpoint, model
  and edits switch. Custom commands wait on E4.
- **S6 done:** a native tab draws the last 40 prompts and what follows them; scrolling to the top
  adds 40 more (Earlier). The conversation stays whole in memory, since the model needs all of it.
- **S5 done:** Bash takes `run_in_background`, and `BashOutput` (new output since the last read,
  with a `filter`) and `KillShell` are tools. A shell keeps the newest 1 MB of its output, shows in
  the Shells panel while it runs and after, and ends with its session. Stop leaves it running, as
  Claude Code does. A shell has no Stop button in the panel yet.
- **E1 chosen:** copies of edited files (owner, 2026-12-19).
- **S3 done:** before Write or Edit first changes a file in a prompt's turn, the file as it was is
  kept in `<session>.undo/` beside the history. `/undo` and Undo on a prompt hide it and what
  follows and put the files back as they were before the earliest undone turn; a file the turn made
  is removed. A file changed since (by hand or a command) is left as it is and named. Redo puts back
  what the undo replaced, unless changed since, and works after a restart. The next prompt makes it
  final: the undone messages leave the conversation through a `replace` record. Changes made by
  commands are not undone, and the notice says so. Switch's own transcript reader does not read the
  `replace` record, so a list row's first prompt can still be an undone one.
- **S4 done:** the Files panel shows what the newest prompt's turn changed, from the files kept for
  undo against the files now, as unified patches. It is read at each turn's end, on Refresh, and
  after an undo or redo. Changes made by commands are not in it.
- **S2 done:** custom commands come from Claude Code's folders (E4, owner 2026-12-19:
  `~/.claude/commands` and the project's `.claude/commands`, so the same files serve Claude tabs).
  A command is its file name; the project's hides the user's; a subfolder shows in its
  description. `description` and `argument-hint` are read from the front matter; `$ARGUMENTS` and
  `$1` to `$9` take what follows; a body with neither gets the arguments added at its end.
  Claude Code's `!` commands and `@` files stay text, since they would run or read without asking.
  The files are read when the tab opens and after each turn. Agents and skills use the same
  folders when M4 and M5 get to them.
- S3 is the item most able to lose work. Its tests come first: a file changed by hand between the
  turn and the undo is never overwritten without saying so; Redo after a restart; a file the turn
  created is removed, one it deleted comes back.
- From here the native tab can be the owner's daily tab. "Experimental" comes off.

### M4. Subagents, MCP, workers, browser, ChatGPT sign-in (24 to 29 days)

| | Item | Days |
|---|---|---|
| A1 | Subagents: Task tool, child sessions, Agents tab, asks from children | 6 |
| A2 | Agent files, agent picker, model and effort per agent | 2.5 |
| A3 | MCP client | 5 |
| A4 | MCP panel, settings, import from OpenCode's config | 2 |
| A5 | Workers bridge cards, folders, update gate | 3 |
| A6 | Browser: OpenCode Browse (MIT) as an MCP server, Chrome and Firefox | 2 to 3 |
| A7 | ChatGPT sign-in, step 1: confirm in OpenAI's own docs that it is open to Switch | 0.5 |
| A8 | ChatGPT sign-in, step 2: the Responses wire format (pulled forward from M6) | 2 to 3 |
| A9 | ChatGPT sign-in, step 3: the sign-in, token refresh in the credential store | 2 |

- **Ends when** a native tab starts two subagents on a cheaper model and a workers job, and all
  three show in the Agents tab with model, effort and state.
- A3 before A5: the bridge is an MCP server. A1 and A3 do not depend on each other and can swap.
- **A6, browser** (owner, 2026-12-19: a Chrome and Firefox extension is a must; wait for M4 rather
  than a stopgap). It is OpenCode Browse (github.com/anomalyco/browse, MIT), which his OpenCode
  config already runs as the `browse` MCP server: a stdio server any MCP client can use, with a
  Chrome extension and a Firefox WebExtension (beta, Firefox 140+) or Firefox's WebDriver BiDi.
  After A3: offer Browse in the MCP list, ask `browse mcp --tools plain` (a client not named
  opencode gets 3 tools otherwise), and count its tools in the fixed tool list. Windows: `browse.exe`
  is unsigned, so Smart App Control blocks it. Research:
  `/mnt/project-files/claude-switch/browser-extension-research.md` (not in the repository).
- **A7 to A9, ChatGPT sign-in** (owner, 2026-12-19: "Add it"). OpenAI's "Sign in with ChatGPT"
  would let a native tab use the owner's ChatGPT plan with no CLI and no gateway: an OAuth sign-in
  in the browser with a callback to a local port, a client registered on the fly for open-source
  and local tools, then requests to the public Responses API (`/v1/responses`, `store: false`,
  `stream: true`, the whole history each time). Rules as described: it runs on the user's own
  machine, keeps the tokens locally (the credential store, D4), charges nothing for the plan and
  serves only the user's own requests; ChatGPT's private backend is not to be called. Usage comes
  from the same pool as Codex, with a weekly cap per app. This came from two write-ups, not
  OpenAI's docs, and one says apps that are not partners wait on a list. **A7 checks that first,
  in OpenAI's own docs; if it is not open to Switch, A8 and A9 stop there and the owner hears why.**
  A8 builds the Responses format on oi-kit's Responses path (it was in M6: through the gateway it
  gains nothing, but a direct OpenAI endpoint needs it). A9 adds the endpoint kind "ChatGPT
  sign-in" in Settings › Native agent. This reverses the plan's "no provider logins" for this one,
  sanctioned route only. They come after A5, in order.
- **A1 done:** the Task tool starts a subagent: a child session on the tab's model, or another of
  the same endpoint that the call names (E10, owner 2026-12-19), with the tab's folder, rules and
  tools but no Task. The Task calls of one reply run at once, 4 unless `/subagents N` sets another
  number for the tab (1 to 16). A child's asks show in the tab with its title, with no Always.
  Stopping the tab stops its children. The Agents panel lists them with model and state, and a row
  opens the child's conversation. A child's history is `<session>.agents/<child>.jsonl`. Not yet:
  agent files and `subagent_type` beyond general-purpose (A2), a Settings default for the number.
- **A2 done (agent files):** Claude Code's agent files (E4), `~/.claude/agents` and the project's
  `.claude/agents`, the project's first. `name`, `description`, `tools`, `model` and `effort` are
  read; the Task tool lists them, and `subagent_type` picks one: its body joins the child's system
  prompt, its tools are the child's only ones, its model is an endpoint id or an alias (`haiku`
  finds the first id holding it; `inherit` or a name the endpoint lacks is the tab's model), and a
  `model` in the call comes first. An unknown name is refused with the list. Not built: an agent
  picker for the tab itself. Claude Code's agents are subagents, and picking one mid-conversation
  would change the system prompt, which restarts the gateway's kept process.
- A1 is where the history shape (plan, D3) is strained first. Check before starting how
  `C/transcript` reads Claude Code's sidechain records, and write children the same way.

### M5. Long sessions, in and out, retirement (17 to 21 days)

| | Item | Days |
|---|---|---|
| L1 | Compaction with preview | 4 |
| L2 | Handover into a native tab | 2 |
| L3 | Native provider as summary writer and search model | 2 |
| L4 | One-off conversion of the owner's OpenCode history (a script, not a feature) | 1 |
| L5 | Web fetch | 1.5 |
| L6 | Skills | 2 |
| L7 | Settings and docs; the default flip below is built only on the owner's word (E7) | 2 |
| L8 | Memory comparison run again, fixes from two weeks of use | 3 |
| L9 | Web search: providers in Settings, SearXNG first (E8) | 2 |

- **Ends at the retirement point** (section 5).
- L1 is built (owner, E2): `/compact` and "Compact this conversation" in the tab's menu, and
  the automatic point of Settings › Handovers, always a compaction in the same session. The summary is the
  handover writer's from Settings (OpenCode's model, then Claude), with the tab's own model only
  when neither can write it. At the point in Settings it lands at once. On a tab whose history is
  cached between turns (Claude and Codex through the gateway, ChatGPT signed in), an automatic one may land
  earlier, from half the point, but only once the tab has been idle for the wait of its endpoint in
  Settings › Native agent. That wait is each endpoint's own (`docs/NATIVE-AGENT.md`): unset, 55 minutes
  for Anthropic, 28 for OpenAI-compatible and 30 for OpenAI Responses, estimates set just before the
  gateway gives an idle conversation up. An offer is said at once. claude-workers #55 (closed by #56)
  has the gateway keep session conversations for the agent's cache life, 59 minutes; #54's Codex part
  (#57) does the same for Codex for 30.
- L8 repeats N9 with subagents and MCP servers running, since those are what grow.

### M6. After retirement, optional (10 to 13 days, not in the total)

- **A headless binary** on `crates/agent`, so claude-workers can use it as an engine (5 days here;
  the bridge's side is claude-workers' work).
- **Responses API**: moved to M4 as A8, for ChatGPT sign-in.
- **Removing the OpenCode chat backend** (`B/opencode_chat`, about 34,000 lines), only on the
  owner's word once native tabs work as well as OpenCode or better (E7; 3 days). The pane stays;
  it is the native tab's.
- **Sandboxing with an auto mode** (owner, E11; 8 to 12 days): commands run in a sandbox (Microsoft
  MXC ProcessContainer on Windows, with no setup; Landlock and seccomp
  on Linux; Seatbelt on macOS). The tab's folder is writable, and the network is off unless
  allowed. A per-tab **auto mode** on top runs commands without asking, but only inside the
  sandbox, as other harnesses do. Outside auto mode, asking and the saved rules work as now, and
  E3's "no allow-all for commands" still holds there.
- Parked, not estimated into M6: **summarising in the background** (the Magic Context research's
  suggestion 1; about 5 days, and it serves Claude tabs too).

## 5. The retirement point

**OpenCode stays as it is until the owner says native tabs work as well or better** (E7,
2026-12-19). Nothing below is built before his word. What he will weigh:

1. M2 to M5 are released and the owner has used native tabs daily.
2. The memory targets (D6) hold in L8's run.
3. His old OpenCode history is converted (L4, a one-off script).

What flipping the defaults would change, once he says so:

- The handover preview's main alternative button is **In native agent**. **In OpenCode** moves into
  the menu beside Codex.
- The ⋯ menu and palette list **New native agent tab…** first. **New OpenCode tab…** stays below.
- **Show OpenCode sessions** defaults to off for a new install. An existing setting is kept.
- The summary writer and search model default stays Haiku. Where the owner chose OpenCode, the
  choice is kept, and the native provider is offered.
- `docs/OPENCODE-CHAT.md` gets a first line saying it is no longer the default.

What does not change at that point: OpenCode tabs, chat and terminal, keep working for anyone who
has OpenCode. Nothing is removed until M6. Claude tabs are never touched by any of this.

Outside Switch: claude-workers can still run OpenCode as a worker engine. That is its own
decision, after M6's headless binary.

## 6. The skip list

| Skipped | Why | Instead |
|---|---|---|
| Code Mode | Needs a JavaScript runtime in the agent | Direct tools, parallel calls |
| Magic Context plugin and sidebar | An OpenCode plugin | Compaction; handover suggestions 3 and 4 on the TODO |
| OpenCode plugins | No plugin API of ours | MCP, skills, custom commands, agent files |
| OpenCode config and Config Studio | Not our config | Settings › Native agent; one-time MCP import |
| Provider logins | Subscription logins are not allowed to a third-party harness | API keys in the OS store; ChatGPT's own sign-in for local tools is A7 to A9 (owner, 2026-12-19), if OpenAI's docs confirm it is open |
| Chat ⇄ Terminal | No terminal program exists | A shell split |
| Server start, version gate, reconnect, uncertain sends, Resend, Adopt | No server | Nothing needed |
| Two clients on one session | One process owns the file | A lock file and a notice |
| Forms beyond the four kinds | Already cut for OpenCode | |
| Language servers | Never shown in Switch; memory | Bash runs the project's own checks |
| Web search | | Built in, over the owner's SearXNG (L9, E8) |
| Sandboxing | | In M6, with an auto mode (E11) |

## 7. Risks

1. **oi-kit is an alpha, and M2 to M5 lean on four more of its parts** (steer, subagents, MCP,
   compaction). Each pin move can break one. Keep the exact pin (D1), move it only between
   milestones, and keep every use behind `crates/agent` so one could be rewritten: steer and
   subagents are a few hundred lines each to replace; MCP on bare `rmcp` is about 3 more days;
   compaction about 4.
2. **Answer quality with non-Claude models.** Prompt and tool-description tuning has no end date
   and no line in the tables. Expect about a day in each milestone, on the owner's PC.
3. **Undo that loses work** (S3). Before-images miss what a Bash command changed. Say so on the
   revert card when the turn ran commands; never restore over a file that changed since.
4. **Rules that let the wrong command through** (P1, P2). PowerShell is harder to parse than bash.
   When the parser is unsure, ask.
5. **The history shape** (D3) was chosen for a flat conversation. Subagents, compaction and
   revert each add record kinds. Each must be skipped cleanly by an older Switch and by
   `Handover::read`. Tests on every new kind.
6. **Provider differences**: tool calls in pieces, parallel calls or not, reasoning fields,
   `max_tokens` names, prompt caching reset by compaction. One recorded fixture set per provider.
7. **Binary size and build time** grow again in M2 (tree-sitter) and M4 (MCP transports). Measure
   as in N0 at the end of each milestone, against the +8 MB limit.
8. **Two agent stacks** to maintain from M2 until M6's removal, about half a year at this pace.
9. **The estimate itself.** The ranges assume M1 lands near its 24 to 28 days. If M1 takes 35,
   scale the rest by the same factor before deciding to go on.

## 8. Decisions for the owner

| | Decision | Options | Suggested |
|---|---|---|---|
| E0 | Go on after M1 | (a) only if N9 meets D6; (b) regardless | **(a).** Memory is the reason for all of it. **Owner chose (b), 2026-12-19.** |
| E1 | How undo restores files | (a) before-images of files Write and Edit touched; (b) a shadow git snapshot of the folder per turn, as OpenCode does | **(a).** No git needed, small, exact for the tools. Its gap (Bash changes) is said on the card. Look at (b) only if the gap bites. **Owner chose this, 2026-12-19.** |
| E2 | Compaction of our own | (a) borrow oi-kit's in M5; (b) handover in place only | **Decide at the end of M4** from use. If asked now: **(a)**, since a compacted session keeps its file, title and undo history. **Owner chose compaction built fully on Switch's own handover writer, written by the handover writer in Settings, with oi-kit's strengths such as an "Errors and fixes" field (shared with Claude tabs), 2026-12-19.** |
| E3 | How far Always goes | (a) command prefixes and path globs, never a dangerous or unparsed command; (b) also a per-tab "allow everything in this folder" | **(a)**, plus one switch per tab: allow Write and Edit inside the tab's folder. No allow-all for commands. **Owner chose this, 2026-12-19.** |
| E4 | Where agents, commands and skills live | (a) Claude Code's folders (`.claude/agents`, `.claude/commands`, `.claude/skills`, user and project); (b) OpenCode's; (c) our own | **(a).** The owner's Claude tabs already use them, and the file shapes are close to what is needed. **Owner chose this, 2026-12-19.** |
| E5 | MCP config | (a) a global list in Switch's own config, plus the project's `.mcp.json` with approval per server; (b) read OpenCode's config live | **(a)**, with a one-time import from OpenCode's. A project file must never start a server unasked. **Owner chose this, 2026-12-19.** |
| E6 | Old OpenCode history | (a) one-off import through the running server; (b) leave it in OpenCode | **(a)**, read-only until continued, no syncing afterwards. Cut it if the owner has nothing there he wants. **Owner chose no feature: convert his history once for him, after the rest, 2026-12-19.** |
| E7 | What "retire" means | (a) flip defaults at M5, remove the chat backend in M6; (b) remove at M5; (c) flip only, keep forever | **(a).** The OpenCode terminal tab stays in any case; it is small. **Owner chose: leave OpenCode as it is until he is satisfied native tabs work as well or better; no default flip and no removal before his word, 2026-12-19.** |
| E8 | Web search | (a) none built in; (b) a built-in tool with a search key | **(a).** An MCP server covers it. **Owner will host SearXNG and asked for the best fit: (b), a built-in tool over a list of providers he can add to, SearXNG first (no extra process per tab), 2026-12-19.** |
| E9 | Cost shown | (a) tokens always, cost when oi-kit's catalogue has a price; (b) tokens only | **(a)**, marked as an estimate.  **Owner chose this, 2026-12-19.** |
| E10 | Subagents' defaults | model: the parent's or a set cheaper one; how many at once | **The parent's model, at most 4 at once**, both in Settings. **Owner chose: the tab's model by default, 4 at once changeable from the chat, and a call or agent file may name a higher or lower model, 2026-12-19.** |
| E11 | Sandboxing | (a) parked; (b) in M6 | **(a).** Come back to it if rules and asking prove too noisy or too weak. **Owner chose (b), with an auto mode that runs commands without asking inside the sandbox, 2026-12-19.** |
| E12 | Milestone order | as written, or M4 before M3 if workers and subagents matter more than undo | **As written.** M3 makes it a daily tab; M4 is larger and riskier. **Owner chose this, 2026-12-19.** |
| E14 | Other model providers | (a) custom endpoints only; (b) presets for the known ones; (c) all that oi-kit brings | **Owner chose (c), 2026-12-20:** "Other providers in the kit - add them all. presets are useful, so are other providers even if most are just openai api." Live voice (not a chat) and `local_inference` (a large native build) are left out. |
| E13 | Instructions and skills without Claude | (a) only Claude Code's files; (b) Switch's own, with Claude's as the fallback | **Owner chose (b), 2026-12-20, as an exception to the freeze on new features.** A global `AGENTS.md` and a `skills` folder in Switch's settings folder, and a project's `.agents/skills`. Project instructions go up to 64 KiB, the global file has 32 KiB of its own. The tab says what was cut, and files over 16 KiB are pointed out to the user and the agent, since they grow unnoticed. The review of #170 (2026-12-20): a project's file is read where it really is and is not sent when it leads out of the project or to a private file; the files chosen in Settings may be links. |

## 9. Not checked

- Nothing was compiled or run. Every day count is an estimate from reading.
- oi-kit's `steer.rs`, `subagent.rs`, `compaction/`, `skills/` and `mcp/` were read at their
  module comments, public types and the README, not line by line. The README says the extension
  manager "still lives in Goose", while `mcp/mod.rs` at the same commit describes a runtime with
  slots, leases and transports. Which is current decides whether A3 is 5 days or 8.
- Whether oi-kit's subagent step fits nested agents and asks from a child was not traced.
- Codex's `command_safety` was listed and its file names read; its dependencies on other Codex
  crates were not followed. `execpolicy`, `windows-sandbox-rs` and `git-utils` were not read.
- How `C/transcript` and `Handover::read` treat Claude Code's sidechain, compaction and rewind
  records was not read. A1, L1 and S3 each start by reading it.
- OpenCode's own feature list was taken from this repository only (what Switch uses), not from
  OpenCode's source or documentation. Features Switch never shows are not in section 3.
- Whether OpenCode's server API returns enough of an old session to import it whole (L4), and
  whether tool results survive, was not recorded.
- Which pane controls need a native answer beyond those named in `Command` and `Status` (N7 traces
  them for M1).
- Whether endpoints the owner uses list models at `/models` and report reasoning effort levels.

  project instructions, with a notice when a file is cut or grows long.
- **The system prompt must be cached** with ChatGPT sign-in: OpenCode found that GPT-6.2 does not cache
  `instructions` ([#64542](https://github.com/anomalyco/opencode/pull/64542)). Measured first, fixed if so.

The comparison with OpenCode 2.6's Rust desktop app and the code to borrow are in `OPENCODE-BORROW.md`.

**The test is real work** (owner, 2026-12-20): the development of Switch itself goes on in a native tab of the test
build. What that needs, to be checked before the move:

- a handover from the Claude tab into a native tab ("In native agent"), Claude and GPT through the gateway;
- the claude-workers bridge, with jobs of up to 4 hours: started, messaged, cancelled, and the agent woken by their
  answers (a call to an MCP server ends after 10 minutes today);
- subagents on another model, skills, the global and project instructions;
- the owner's standing rules for Switch: they are in Claude Code's memory folder, which native tabs do not read, so
  they go into this repository's `AGENTS.md`;
- the test build in a folder of its own, so that building Switch never replaces or ends the running one;
- the way back: the session handed over to a Claude tab if the test build fails.

### After native tabs are stable on Windows

| | Item | State |
|---|---|---|
| | Linux and macOS: auto mode's sandbox moves from our own Landlock, seccomp and `sandbox-exec` rules to MXC (bubblewrap, Seatbelt), so all three systems use one borrowed sandbox | not started |

It needs MXC proven on Windows first, without telemetry. To settle then: on Linux bubblewrap may have
to be installed, and some distributions restrict the user namespaces it needs; where it cannot run,
auto mode is not offered and commands ask. The current sandbox stays until then.

### Candidates from OpenCode

All agreed by the owner on 2026-12-20 and being built (M6 above). Read on 2026-12-20 from the docs, releases
and issues of OpenCode 2.6.5 (CLI and desktop), not by running it. "Missing" is from reading our code.

| | Candidate | Today in native tabs | Source |
|---|---|---|---|
| 2 | Goals, with a separate reviewer that says when the goal is met | Only in Claude tabs | [#59437](https://github.com/anomalyco/opencode/pull/59437) |
| 3 | Continue a subagent with its context; optionally in the background (blocking stays the default) | Task blocks and is one-shot | [#64073](https://github.com/anomalyco/opencode/issues/64073) |
| 4 | `/btw`: a side question that is not added to the conversation | Native tabs use the effective model context in a tool-free request, disclose trimming and token usage, and cancel the request on tab close | [docs](https://opencode.ai/docs/cli/tui) |
| 5 | Continue after a usage limit | The tab says the account is out of usage. Needs the reset time from the gateway | [#43126](https://github.com/anomalyco/opencode/issues/43126) |
| 6 | Comment on lines of a diff | Select lines in the current diff and add comments to the message draft | [#64410](https://github.com/anomalyco/opencode/pull/64410) |
| 7 | `@` file picker in the message box | Native tabs complete relative paths with ignore rules and a bounded background scan | [docs](https://opencode.ai/docs/cli/tui) |
| 8 | Fork from an earlier prompt | A new tab replays the journal up to the prompt and opens it as a draft, with its own live jobs and permission switches off | [2.6.0](https://github.com/anomalyco/opencode/releases/tag/v2.6.0) |
| 9 | Start a tab in a new worktree | The native tab menu creates a linked checkout and shows how to initialize its submodules | [docs](https://opencode.ai/docs/tools) |
| | Show running entries at the top of the side panel | Both chat types combine subagents and workers and sort active entries first, using the reported start time when available | Owner, 2026-12-20 |

From Claude Code (2026-12-20), also only candidates: after an auto mode block, ask "once, this session, always" instead of
only refusing; let one step of code run several tool calls (its Code Mode), which pays off for bulk MCP work only.

Where OpenCode does better at something we have: it keeps the full text of cut command output in a file;
turns off pagers, editors and git password prompts for commands; Read takes pictures and PDFs;
compaction keeps about 15,000 recent tokens word for word (touches E2); a dropped MCP server reconnects.

### What changed from the first roadmap

- **Added:** the browser (A6), ChatGPT sign-in (A7 to A9, with Responses pulled forward from M6),
  web search (L9), the gateway session header, the "Errors and fixes" field.
- **Changed:** compaction is Switch's own handover writer, not oi-kit's (E2); history import is a
  one-off converter, not a feature (E6); OpenCode stays the default and stays in the code until
  the owner says native tabs work as well or better (E7), so M5 no longer ends with the flip.
- **Moved:** sandboxing with auto mode went from parked to M6, started now (E11).
- **Gate dropped:** M2 started without waiting for the N9 numbers (E0).

## 2. Where this was read

| | Where | Finding |
|---|---|---|
| R | `B/opencode_chat/types.rs` `Command` | What the pane can ask for today: `Send`, `Handover`, `SendCommitRevert`, `Adopt`, `Resend`, `TakeBack`, `Stop`, `SendNow`, `Earlier`, `Agent`, `Model`, `Permission` (with a reject message), `FormReply`, `FormCancel`, `ListSessions`, `CheckSession`, `ViewChild`, `Slash`, `Compact`, `RevertStage`, `RevertClear`, `RefreshDiff`, `RefreshMcp`, the two Magic Context commands, `StartServer`, `RetryHistory`. This is the parity list. |
| R | `types.rs` `Status`, `B/opencode_chat/panels.rs` `PanelSnapshot` | What the pane can show: models with `variants` and `images`, agents, commands, `CompactionState` with a preview, `RevertInfo`, `outgoing`, `asks`, and panels for shells, workers, children, context and cost, MCP, to-dos, diff, Magic Context. |
| R | `types.rs` `FormAsk`, `FieldKind` | Forms are Text, One, Many, YesNo. `PermissionAsk` and `FormAsk` carry `subagent`. |
| R | `B/view/opencode/slash.rs` | Client slash actions: Compact, Undo, Redo, Model, Agent, Sessions, Terminal. The rest are server commands. |
| R | `docs/OPENCODE-CHAT.md` | Sending rules (decisions 4 to 7), the Agents tab (64 descendants, model and effort per child), Shells (512 calls, background jobs), workers cards, notifications, Sessions and Ctrl+K, Chat ⇄ Terminal. |
| R | `B/opencode_chat/session/worker_runs.rs`, `B/bridge_folders.rs`, `C/bridge/folders.rs` | A worker job is found from a `cliworkers` run call's answer and its state file. The folders come from config kinds `OpenCode`, `Claude`, `Project`. |
| R | `docs/WORKERS-CLI.md` item 6 | The update gate checks the bridge binary that OpenCode's config registers. A native MCP config needs the same check. |
| R | `B/opencode_chat/magic_context.rs`, `docs/research/magic-context/README.md` | Magic Context is an OpenCode plugin with its own loopback RPC. Switch only reads its sidebar. The research's six handover suggestions do not need the plugin. |
| R | `docs/DESIGN.md` (handover, search by meaning) | OpenCode is also the optional summary writer and search model, through `opencode run`. |
| R | `B/opencode_status.rs` | Settings › OpenCode: CLI status, service restart, Config Studio. |
| R | Goose `crates/oi-kit-agent/src` and its README | Present: `steer.rs` (`SteerOperation`), `subagent.rs` (`SubagentRunner`, `SubagentOperation`), `compaction/`, `slash_command.rs`, `command.rs`, `skills/`, `mcp/` (stdio and streamable HTTP, host trait, tool schema normalizing), `extension.rs`. |
| R | Codex `codex-rs/shell-command/src/command_safety/`, `parse_command.rs` | Dangerous-command checks for bash and PowerShell, with tree-sitter parsers. Apache-2.0, `NOTICE` at the root. |
| R | Codex tree | `execpolicy`, `windows-sandbox-rs` (with an elevated setup program), `git-utils` exist. Listed only, not read. |

Sizes, for the removal in M6: `B/opencode_chat` is about 34,000 lines, `B/view/opencode` about
25,000 (the pane, which stays), the tab and status files about 4,000.

## 3. OpenCode's features in Switch, one by one

**Build** = written here. **Borrow** = taken from the named source. **Skip** = not done, with what
stands in. Order is the item id in section 4.

### Sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Sessions list rows, `title:` and `in:` search, Ctrl+K | **Build.** An index over `<data folder>/native/`, read off the window thread. A "Native" badge. Reuses the Sessions switch and open path of the OpenCode rows. | 3 | S1 |
| Session titles | **Build.** First prompt at once, then one tool-less request for a title. | 1 | S1 |
| Reopen after restart | M1 (N7). | | |
| `/sessions` picker in the chat | **Build.** `ListSessions` answered from the same index. | 1 | S2 |
| Parent and child links, children out of Sessions | **Build** with subagents: a child file names its parent. | in A1 | A1 |
| Earlier pages (`Earlier`, `has_earlier`) | **Build.** Load the tail first, page back through the file. | 1 | S6 |
| Verifying folder and project before opening, moved and deleted sessions on a server | **Skip. No sense:** the file is the session. A missing file or folder is one notice. | | |

### Sending

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Send while a turn runs (steer) | **Borrow** oi-kit `SteerOperation` (Apache-2.0): the message goes in between a tool result and the next model call. Through the owner's gateway it must go as `<system-reminder>` text beside the tool results; plain user text there ends the gateway's run and starts a fresh one. | 3 for the four rows | P4 |
| Queue, "Queued" until delivered | **Build** on the pane's `outgoing` states. Delivery is a record in the file. | | P4 |
| Take back | **Build.** Remove from the in-process queue, `PutBack` the text. No lost-reply cases. | | P4 |
| Stop and send now, held after Stop | **Build.** Cancel the step, start the next turn with what waits. After a plain Stop the queue is held and shows "Not sent", as decision 7 says. | | P4 |
| Uncertain sends, Resend, Adopt, the server reconciliation | **Skip. No sense** in one process. The unsent text is still saved with the tab's row. | | |
| Pictures in prompts | **Build.** Image parts for models that take them; `images` from the provider's model data. | 1.5 | P8 |

### Permissions, questions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Once, Reject | M1 (N4). | | |
| Reject with a reason | **Build.** The reason becomes the tool result's text. | 0.5 | P3 |
| Always, saved rules | **Build.** Rules per folder and global: command prefix for Bash, path glob for Write and Edit, server and tool for MCP. `PermissionAsk::save` names what Always would save. A Settings list to remove them. | 3 | P1 |
| Knowing a dangerous command | **Borrow** Codex `command_safety` and `parse_command.rs` (Apache-2.0, copied with headers as in the plan). A saved rule never covers a command these call dangerous, or one they cannot parse. Brings tree-sitter (C). | 3 | P2 |
| Asks from subagents | **Build** with subagents: the ask carries `subagent`, the answer goes to the child. | in A1 | A1 |
| Questions and forms | **Build.** A tool named `AskUserQuestion` mapped to `FormAsk` (Text, One, Many, YesNo). | 2 | P5 |
| Forms the pane cannot show, sign-in forms | **Skip.** Our own tool only makes the four kinds. | | |

### Changes to files

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Revert and redo with diffs (`RevertStage`, `RevertClear`, `SendCommitRevert`) | **Build.** Before-images of every file Write and Edit touch, kept per turn beside the session. Staging hides the messages and restores the files; Redo puts both back; a new prompt commits. A record in the file marks the boundary (history stays append-only). Decision E1. | 5 | S3 |
| Per-turn diff in Files | **Build** from the same before-images. | 1.5 | S4 |
| Diff cards on Write and Edit | M1. | | |

### Long sessions

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Compaction, `/compact` | **Build on Switch's handover writer** (owner, E2): the summary is written by the handover writer in Settings, with the "Errors and fixes" field borrowed from oi-kit's compaction. The session keeps its file, title and undo history. | 4 | L1 |
| Context and cost panel | **Build.** Tokens from `usage`. Cost only when the catalogue has prices (E9). Children added in A1. | 1 | P9 |
| Magic Context sidebar and plugin | **Skip. No sense:** it is an OpenCode plugin. The panel is hidden. **Instead:** compaction (L1), and the research's handover suggestions 3 and 4, which improve every handover and belong on `docs/TODO.md`, not here. | | |

### Agents and tools

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Subagents, Agents tab, reading a child, nested agents | **Borrow** oi-kit `SubagentOperation` / `SubagentRunner` for running and delivering results. **Build** the `Task` tool, child session files, the mapping to `PanelSnapshot::children` and `ViewChild`. | 6 | A1 |
| Model and effort per subagent | **Build.** From the agent's definition, else the parent's. Shown as today. | in A2 | A2 |
| Agent picker | **Build.** Agent definitions as Markdown files with front matter (E4): prompt, tools, model, effort. Two built in: build, and plan (no Write, Edit, Bash). | 2.5 | A2 |
| Model picker with variants | **Build** on oi-kit's providers. Several endpoint profiles, each with a key. Models from the endpoint's `/models`, else typed. Variants are reasoning effort levels where the model has them. | 4 | P7 |
| Slash commands | **Build.** Client ones as today (compact, undo, redo, model, agent, sessions). Custom ones from Markdown files (E4). oi-kit's `SlashCommandOperation` is not needed: the pane dispatches. | 1.5 | S2 |
| To-dos, Tasks panel | **Build.** `TodoWrite` under Claude Code's shape; the panel projection exists. | 1 | P6 |
| Background shells, Shells panel | **Build.** `run_in_background` on Bash, `BashOutput`, `KillShell`. The process is ours, so a shell's state is known, not inferred. Shells end with the tab. | 3.5 | S5 |
| MCP servers | **Borrow** oi-kit `mcp/` on `rmcp` (stdio and HTTP). **Build** the config (E5), asking before an MCP tool runs, and ending server process trees. | 5 | A3 |
| MCP status panel, refresh | **Build** the mapping to `McpLoadState`. A one-time import of the servers in OpenCode's config. | 2 | A4 |
| Workers bridge job cards | **Build.** `worker_runs.rs` already reads a direct `cliworkers_run` call; the script path goes away. A `Native` kind in `C/bridge/folders.rs`. The update gate (`WORKERS-CLI.md`, item 6) reads the native config too. | 3 | A5 |
| Web fetch | **Build.** One URL to text, size-capped, asks first. | 1.5 | L5 |
| Web search | **Build** (owner, E8): a `WebSearch` tool over a list of search providers in Settings (kind, base URL, an optional key in the credential store, one default). SearXNG first (its JSON API; `search.formats` in its `settings.yml` must include `json`), with room for Brave, Tavily or Exa. No extra process per tab. Search MCP servers still work beside it. | 2 | L9 |
| Skills | **Borrow** oi-kit `skills/` (discovery, arguments). **Build** the tool that loads one. | 2 | L6 |
| Code Mode (`execute`, inner calls, script jobs) | **Skip. No sense:** it needs a JavaScript runtime inside the agent, which is the memory this work removes. **Instead:** direct tools, several calls in one reply. | | |
| OpenCode plugins | **Skip.** No plugin API. **Instead:** MCP servers, skills, custom commands, agent files. | | |
| OpenCode config, Config Studio, Settings › OpenCode | **Skip** for native tabs. Settings › Native agent holds providers, rules, MCP. The OpenCode page stays while OpenCode tabs exist. | | |
| Other model providers | **Build** (owner, E14): all that oi-kit brings, from its own definitions and clients, by API key or token. | 3 | P11 |
| Provider logins | **Skip.** API keys only (plan, D4). No subscription login of any vendor but ChatGPT's own (A7 to A9). | | |
| Language servers OpenCode starts | **Skip.** Switch shows nothing of them, and they cost memory. | | |

### The tab

| Feature today | Verdict | Days | Order |
|---|---|---|---|
| Notifications, "Waiting for you", marks kept over a restart | **Build** on `B/attention.rs` as the OpenCode chat does: asks, turn end, failure. | 1 | P10 |
| Chat ⇄ Terminal on the same session | **Skip. No sense:** there is no terminal program. A plain shell split stays possible. | | |
| Start server, `service.json`, version gate, replace warning, reconnect, gapped streams | **Skip. No sense:** no server. | | |
| Two clients on one session | **Skip.** One Switch process owns a session file (a lock file). | | |
| Handover out of a native tab | M1 (N8). | | |
| Handover into a native tab | **Build.** "In native agent" beside "In OpenCode" in the handover preview, through `Command::Handover`. | 2 | L2 |
| Summary writer and search-by-meaning model | **Build.** The native provider as a third choice beside Haiku and OpenCode, under the same consent and data rules. | 2 | L3 |
| Existing OpenCode history | **No feature** (owner, E6): a one-off conversion for the owner instead, the example `crates/agent/examples/convert_opencode`, run once on his PC through OpenCode's server: a dry run by default, `--write` to write. | 1 | L4 |

## 4. Milestones

One item per branch, merged when CI is green on the three systems, released only on the owner's
word after the Fable review, as `docs/TODO.md` says. Each milestone ends with a release the owner
can use. Items inside a milestone are in order.

### M2. A tab to leave working (18 to 21 days)

| | Item | Days |
|---|---|---|
| P1 | Saved rules and Always (done: Always saves a command's start or a folder's files per folder; the tab menu's switch for edits; Settings lists and removes them) | 3 |
| P2 | Codex command safety behind the rules (done: `crates/agent/src/command_safety`, Codex 8aedba0c) | 3 |
| P3 | Reject with a reason (done: the reason is the call's result) | 0.5 |
| P4 | Steer, queue, Take back, Stop and send now (done: steered after a step's results; Take back until it goes in) | 3 |
| P5 | Question forms (done: `AskUserQuestion` as a form; answers are its result) | 2 |
| P6 | To-dos and Tasks (done: `TodoWrite`, the Tasks panel shows its newest list) | 1 |
| P7 | Provider profiles, model picker, effort variants (done: every endpoint's models in the picker with the effort levels the gateway lists; a pick reopens the session on the new model once the turn is over) | 4 |
| P8 | Pictures in prompts (done: Attach and paste in a native tab; kept in the history as Claude Code writes them) | 1.5 |
| P9 | Context and cost panel (done: the step's tokens, and the cost as an estimate from oi-kit's catalogue prices, or "unknown" when it has none, E9 as the owner chose) | 1 |
| P10 | Notifications (done: questions and turn ends mark the tab; seen marks kept over a restart, and a closed tab's questions ask again) | 1 |

- **Ends when** the owner gives a native tab a job, allows `cargo` once with Always, walks away, and
  is called back only for a real question.
- P2 before any rule can let Bash run unasked. Until P2 lands, Always is offered for Write and Edit
  only.
- P7 needs recorded streams for each provider added (plan, N1). Count one day per provider past
  the first two; they are in the range.
- The `--native-agent` flag (plan, D9) comes off at the end of M2: the tab is in the menu, marked
  experimental. Done: the menu and the palette show it, Settings shows its page, and the flag is
  still accepted and does nothing.

### M3. Sessions and undo (16 to 19 days)

| | Item | Days |
|---|---|---|
| S1 | Sessions list, search, Ctrl+K, titles | 4 |
| S2 | `/sessions` picker, slash menu, custom commands | 2.5 |
| S3 | Revert and redo | 5 |
| S4 | Files: the turn's diff | 1.5 |
| S5 | Background shells and the Shells panel | 3.5 |
| S6 | Earlier pages for long histories | 1 |

- **Ends when** the owner finds last week's native session from Ctrl+K, reopens it, and undoes a
  turn he did not like, with its files.
- **S1 done:** native sessions are rows of the Sessions list with a "Native" badge, found by
  `title:` and `in:` and in Ctrl+K, and open into a native tab on the endpoint that has their model.
  After the first finished turn the model names the session in one request with no tools; the title
  is saved as Claude Code's `ai-title` record, so a rename still comes first.
- **S2 so far:** `/sessions` and `/model` work in a native tab (the status names the built-in
  commands a chat answers; the rest go to the model as text). The picker lists the folder's saved
  native sessions; a choice opens in its own tab, and a new session keeps the tab's endpoint, model
  and edits switch. Custom commands wait on E4.
- **S6 done:** a native tab draws the last 40 prompts and what follows them; scrolling to the top
  adds 40 more (Earlier). The conversation stays whole in memory, since the model needs all of it.
- **S5 done:** Bash takes `run_in_background`, and `BashOutput` (new output since the last read,
  with a `filter`) and `KillShell` are tools. A shell keeps the newest 1 MB of its output, shows in
  the Shells panel while it runs and after, and ends with its session. Stop leaves it running, as
  Claude Code does. A shell has no Stop button in the panel yet.
- **E1 chosen:** copies of edited files (owner, 2026-12-19).
- **S3 done:** before Write or Edit first changes a file in a prompt's turn, the file as it was is
  kept in `<session>.undo/` beside the history. `/undo` and Undo on a prompt hide it and what
  follows and put the files back as they were before the earliest undone turn; a file the turn made
  is removed. A file changed since (by hand or a command) is left as it is and named. Redo puts back
  what the undo replaced, unless changed since, and works after a restart. The next prompt makes it
  final: the undone messages leave the conversation through a `replace` record. Changes made by
  commands are not undone, and the notice says so. Switch's own transcript reader does not read the
  `replace` record, so a list row's first prompt can still be an undone one.
- **S4 done:** the Files panel shows what the newest prompt's turn changed, from the files kept for
  undo against the files now, as unified patches. It is read at each turn's end, on Refresh, and
  after an undo or redo. Changes made by commands are not in it.
- **S2 done:** custom commands come from Claude Code's folders (E4, owner 2026-12-19:
  `~/.claude/commands` and the project's `.claude/commands`, so the same files serve Claude tabs).
  A command is its file name; the project's hides the user's; a subfolder shows in its
  description. `description` and `argument-hint` are read from the front matter; `$ARGUMENTS` and
  `$1` to `$9` take what follows; a body with neither gets the arguments added at its end.
  Claude Code's `!` commands and `@` files stay text, since they would run or read without asking.
  The files are read when the tab opens and after each turn. Agents and skills use the same
  folders when M4 and M5 get to them.
- S3 is the item most able to lose work. Its tests come first: a file changed by hand between the
  turn and the undo is never overwritten without saying so; Redo after a restart; a file the turn
  created is removed, one it deleted comes back.
- From here the native tab can be the owner's daily tab. "Experimental" comes off.

### M4. Subagents, MCP, workers, browser, ChatGPT sign-in (24 to 29 days)

| | Item | Days |
|---|---|---|
| A1 | Subagents: Task tool, child sessions, Agents tab, asks from children | 6 |
| A2 | Agent files, agent picker, model and effort per agent | 2.5 |
| A3 | MCP client | 5 |
| A4 | MCP panel, settings, import from OpenCode's config | 2 |
| A5 | Workers bridge cards, folders, update gate | 3 |
| A6 | Browser: OpenCode Browse (MIT) as an MCP server, Chrome and Firefox | 2 to 3 |
| A7 | ChatGPT sign-in, step 1: confirm in OpenAI's own docs that it is open to Switch | 0.5 |
| A8 | ChatGPT sign-in, step 2: the Responses wire format (pulled forward from M6) | 2 to 3 |
| A9 | ChatGPT sign-in, step 3: the sign-in, token refresh in the credential store | 2 |

- **Ends when** a native tab starts two subagents on a cheaper model and a workers job, and all
  three show in the Agents tab with model, effort and state.
- A3 before A5: the bridge is an MCP server. A1 and A3 do not depend on each other and can swap.
- **A6, browser** (owner, 2026-12-19: a Chrome and Firefox extension is a must; wait for M4 rather
  than a stopgap). It is OpenCode Browse (github.com/anomalyco/browse, MIT), which his OpenCode
  config already runs as the `browse` MCP server: a stdio server any MCP client can use, with a
  Chrome extension and a Firefox WebExtension (beta, Firefox 140+) or Firefox's WebDriver BiDi.
  After A3: offer Browse in the MCP list, ask `browse mcp --tools plain` (a client not named
  opencode gets 3 tools otherwise), and count its tools in the fixed tool list. Windows: `browse.exe`
  is unsigned, so Smart App Control blocks it. Research:
  `/mnt/project-files/claude-switch/browser-extension-research.md` (not in the repository).
- **A7 to A9, ChatGPT sign-in** (owner, 2026-12-19: "Add it"). OpenAI's "Sign in with ChatGPT"
  would let a native tab use the owner's ChatGPT plan with no CLI and no gateway: an OAuth sign-in
  in the browser with a callback to a local port, a client registered on the fly for open-source
  and local tools, then requests to the public Responses API (`/v1/responses`, `store: false`,
  `stream: true`, the whole history each time). Rules as described: it runs on the user's own
  machine, keeps the tokens locally (the credential store, D4), charges nothing for the plan and
  serves only the user's own requests; ChatGPT's private backend is not to be called. Usage comes
  from the same pool as Codex, with a weekly cap per app. This came from two write-ups, not
  OpenAI's docs, and one says apps that are not partners wait on a list. **A7 checks that first,
  in OpenAI's own docs; if it is not open to Switch, A8 and A9 stop there and the owner hears why.**
  A8 builds the Responses format on oi-kit's Responses path (it was in M6: through the gateway it
  gains nothing, but a direct OpenAI endpoint needs it). A9 adds the endpoint kind "ChatGPT
  sign-in" in Settings › Native agent. This reverses the plan's "no provider logins" for this one,
  sanctioned route only. They come after A5, in order.
- **A1 done:** the Task tool starts a subagent: a child session on the tab's model, or another of
  the same endpoint that the call names (E10, owner 2026-12-19), with the tab's folder, rules and
  tools but no Task. The Task calls of one reply run at once, 4 unless `/subagents N` sets another
  number for the tab (1 to 16). A child's asks show in the tab with its title, with no Always.
  Stopping the tab stops its children. The Agents panel lists them with model and state, and a row
  opens the child's conversation. A child's history is `<session>.agents/<child>.jsonl`. Not yet:
  agent files and `subagent_type` beyond general-purpose (A2), a Settings default for the number.
- **A2 done (agent files):** Claude Code's agent files (E4), `~/.claude/agents` and the project's
  `.claude/agents`, the project's first. `name`, `description`, `tools`, `model` and `effort` are
  read; the Task tool lists them, and `subagent_type` picks one: its body joins the child's system
  prompt, its tools are the child's only ones, its model is an endpoint id or an alias (`haiku`
  finds the first id holding it; `inherit` or a name the endpoint lacks is the tab's model), and a
  `model` in the call comes first. An unknown name is refused with the list. Not built: an agent
  picker for the tab itself. Claude Code's agents are subagents, and picking one mid-conversation
  would change the system prompt, which restarts the gateway's kept process.
- A1 is where the history shape (plan, D3) is strained first. Check before starting how
  `C/transcript` reads Claude Code's sidechain records, and write children the same way.

### M5. Long sessions, in and out, retirement (17 to 21 days)

| | Item | Days |
|---|---|---|
| L1 | Compaction with preview | 4 |
| L2 | Handover into a native tab | 2 |
| L3 | Native provider as summary writer and search model | 2 |
| L4 | One-off conversion of the owner's OpenCode history (a script, not a feature) | 1 |
| L5 | Web fetch | 1.5 |
| L6 | Skills | 2 |
| L7 | Settings and docs; the default flip below is built only on the owner's word (E7) | 2 |
| L8 | Memory comparison run again, fixes from two weeks of use | 3 |
| L9 | Web search: providers in Settings, SearXNG first (E8) | 2 |

- **Ends at the retirement point** (section 5).
- L1 is built (owner, E2): `/compact` and "Compact this conversation" in the tab's menu, and
  the automatic point of Settings › Handovers, always a compaction in the same session. The summary is the
  handover writer's from Settings (OpenCode's model, then Claude), with the tab's own model only
  when neither can write it. At the point in Settings it lands at once. On a tab whose history is
  cached between turns (Claude and Codex through the gateway, ChatGPT signed in), an automatic one may land
  earlier, from half the point, but only once the tab has been idle for the wait of its endpoint in
  Settings › Native agent. That wait is each endpoint's own (`docs/NATIVE-AGENT.md`): unset, 55 minutes
  for Anthropic, 28 for OpenAI-compatible and 30 for OpenAI Responses, estimates set just before the
  gateway gives an idle conversation up. An offer is said at once. claude-workers #55 (closed by #56)
  has the gateway keep session conversations for the agent's cache life, 59 minutes; #54's Codex part
  (#57) does the same for Codex for 30.
- L8 repeats N9 with subagents and MCP servers running, since those are what grow.

### M6. After retirement, optional (10 to 13 days, not in the total)

- **A headless binary** on `crates/agent`, so claude-workers can use it as an engine (5 days here;
  the bridge's side is claude-workers' work).
- **Responses API**: moved to M4 as A8, for ChatGPT sign-in.
- **Removing the OpenCode chat backend** (`B/opencode_chat`, about 34,000 lines), only on the
  owner's word once native tabs work as well as OpenCode or better (E7; 3 days). The pane stays;
  it is the native tab's.
- **Sandboxing with an auto mode** (owner, E11; 8 to 12 days): commands run in a sandbox (Microsoft
  MXC ProcessContainer on Windows, with no setup; Landlock and seccomp
  on Linux; Seatbelt on macOS). The tab's folder is writable, and the network is off unless
  allowed. A per-tab **auto mode** on top runs commands without asking, but only inside the
  sandbox, as other harnesses do. Outside auto mode, asking and the saved rules work as now, and
  E3's "no allow-all for commands" still holds there.
- Parked, not estimated into M6: **summarising in the background** (the Magic Context research's
  suggestion 1; about 5 days, and it serves Claude tabs too).

## 5. The retirement point

**OpenCode stays as it is until the owner says native tabs work as well or better** (E7,
2026-12-19). Nothing below is built before his word. What he will weigh:

1. M2 to M5 are released and the owner has used native tabs daily.
2. The memory targets (D6) hold in L8's run.
3. His old OpenCode history is converted (L4, a one-off script).

What flipping the defaults would change, once he says so:

- The handover preview's main alternative button is **In native agent**. **In OpenCode** moves into
  the menu beside Codex.
- The ⋯ menu and palette list **New native agent tab…** first. **New OpenCode tab…** stays below.
- **Show OpenCode sessions** defaults to off for a new install. An existing setting is kept.
- The summary writer and search model default stays Haiku. Where the owner chose OpenCode, the
  choice is kept, and the native provider is offered.
- `docs/OPENCODE-CHAT.md` gets a first line saying it is no longer the default.

What does not change at that point: OpenCode tabs, chat and terminal, keep working for anyone who
has OpenCode. Nothing is removed until M6. Claude tabs are never touched by any of this.

Outside Switch: claude-workers can still run OpenCode as a worker engine. That is its own
decision, after M6's headless binary.

## 6. The skip list

| Skipped | Why | Instead |
|---|---|---|
| Code Mode | Needs a JavaScript runtime in the agent | Direct tools, parallel calls |
| Magic Context plugin and sidebar | An OpenCode plugin | Compaction; handover suggestions 3 and 4 on the TODO |
| OpenCode plugins | No plugin API of ours | MCP, skills, custom commands, agent files |
| OpenCode config and Config Studio | Not our config | Settings › Native agent; one-time MCP import |
| Provider logins | Subscription logins are not allowed to a third-party harness | API keys in the OS store; ChatGPT's own sign-in for local tools is A7 to A9 (owner, 2026-12-19), if OpenAI's docs confirm it is open |
| Chat ⇄ Terminal | No terminal program exists | A shell split |
| Server start, version gate, reconnect, uncertain sends, Resend, Adopt | No server | Nothing needed |
| Two clients on one session | One process owns the file | A lock file and a notice |
| Forms beyond the four kinds | Already cut for OpenCode | |
| Language servers | Never shown in Switch; memory | Bash runs the project's own checks |
| Web search | | Built in, over the owner's SearXNG (L9, E8) |
| Sandboxing | | In M6, with an auto mode (E11) |

## 7. Risks

1. **oi-kit is an alpha, and M2 to M5 lean on four more of its parts** (steer, subagents, MCP,
   compaction). Each pin move can break one. Keep the exact pin (D1), move it only between
   milestones, and keep every use behind `crates/agent` so one could be rewritten: steer and
   subagents are a few hundred lines each to replace; MCP on bare `rmcp` is about 3 more days;
   compaction about 4.
2. **Answer quality with non-Claude models.** Prompt and tool-description tuning has no end date
   and no line in the tables. Expect about a day in each milestone, on the owner's PC.
3. **Undo that loses work** (S3). Before-images miss what a Bash command changed. Say so on the
   revert card when the turn ran commands; never restore over a file that changed since.
4. **Rules that let the wrong command through** (P1, P2). PowerShell is harder to parse than bash.
   When the parser is unsure, ask.
5. **The history shape** (D3) was chosen for a flat conversation. Subagents, compaction and
   revert each add record kinds. Each must be skipped cleanly by an older Switch and by
   `Handover::read`. Tests on every new kind.
6. **Provider differences**: tool calls in pieces, parallel calls or not, reasoning fields,
   `max_tokens` names, prompt caching reset by compaction. One recorded fixture set per provider.
7. **Binary size and build time** grow again in M2 (tree-sitter) and M4 (MCP transports). Measure
   as in N0 at the end of each milestone, against the +8 MB limit.
8. **Two agent stacks** to maintain from M2 until M6's removal, about half a year at this pace.
9. **The estimate itself.** The ranges assume M1 lands near its 24 to 28 days. If M1 takes 35,
   scale the rest by the same factor before deciding to go on.

## 8. Decisions for the owner

| | Decision | Options | Suggested |
|---|---|---|---|
| E0 | Go on after M1 | (a) only if N9 meets D6; (b) regardless | **(a).** Memory is the reason for all of it. **Owner chose (b), 2026-12-19.** |
| E1 | How undo restores files | (a) before-images of files Write and Edit touched; (b) a shadow git snapshot of the folder per turn, as OpenCode does | **(a).** No git needed, small, exact for the tools. Its gap (Bash changes) is said on the card. Look at (b) only if the gap bites. **Owner chose this, 2026-12-19.** |
| E2 | Compaction of our own | (a) borrow oi-kit's in M5; (b) handover in place only | **Decide at the end of M4** from use. If asked now: **(a)**, since a compacted session keeps its file, title and undo history. **Owner chose compaction built fully on Switch's own handover writer, written by the handover writer in Settings, with oi-kit's strengths such as an "Errors and fixes" field (shared with Claude tabs), 2026-12-19.** |
| E3 | How far Always goes | (a) command prefixes and path globs, never a dangerous or unparsed command; (b) also a per-tab "allow everything in this folder" | **(a)**, plus one switch per tab: allow Write and Edit inside the tab's folder. No allow-all for commands. **Owner chose this, 2026-12-19.** |
| E4 | Where agents, commands and skills live | (a) Claude Code's folders (`.claude/agents`, `.claude/commands`, `.claude/skills`, user and project); (b) OpenCode's; (c) our own | **(a).** The owner's Claude tabs already use them, and the file shapes are close to what is needed. **Owner chose this, 2026-12-19.** |
| E5 | MCP config | (a) a global list in Switch's own config, plus the project's `.mcp.json` with approval per server; (b) read OpenCode's config live | **(a)**, with a one-time import from OpenCode's. A project file must never start a server unasked. **Owner chose this, 2026-12-19.** |
| E6 | Old OpenCode history | (a) one-off import through the running server; (b) leave it in OpenCode | **(a)**, read-only until continued, no syncing afterwards. Cut it if the owner has nothing there he wants. **Owner chose no feature: convert his history once for him, after the rest, 2026-12-19.** |
| E7 | What "retire" means | (a) flip defaults at M5, remove the chat backend in M6; (b) remove at M5; (c) flip only, keep forever | **(a).** The OpenCode terminal tab stays in any case; it is small. **Owner chose: leave OpenCode as it is until he is satisfied native tabs work as well or better; no default flip and no removal before his word, 2026-12-19.** |
| E8 | Web search | (a) none built in; (b) a built-in tool with a search key | **(a).** An MCP server covers it. **Owner will host SearXNG and asked for the best fit: (b), a built-in tool over a list of providers he can add to, SearXNG first (no extra process per tab), 2026-12-19.** |
| E9 | Cost shown | (a) tokens always, cost when oi-kit's catalogue has a price; (b) tokens only | **(a)**, marked as an estimate.  **Owner chose this, 2026-12-19.** |
| E10 | Subagents' defaults | model: the parent's or a set cheaper one; how many at once | **The parent's model, at most 4 at once**, both in Settings. **Owner chose: the tab's model by default, 4 at once changeable from the chat, and a call or agent file may name a higher or lower model, 2026-12-19.** |
| E11 | Sandboxing | (a) parked; (b) in M6 | **(a).** Come back to it if rules and asking prove too noisy or too weak. **Owner chose (b), with an auto mode that runs commands without asking inside the sandbox, 2026-12-19.** |
| E12 | Milestone order | as written, or M4 before M3 if workers and subagents matter more than undo | **As written.** M3 makes it a daily tab; M4 is larger and riskier. **Owner chose this, 2026-12-19.** |
| E14 | Other model providers | (a) custom endpoints only; (b) presets for the known ones; (c) all that oi-kit brings | **Owner chose (c), 2026-12-20:** "Other providers in the kit - add them all. presets are useful, so are other providers even if most are just openai api." Live voice (not a chat) and `local_inference` (a large native build) are left out. |
| E13 | Instructions and skills without Claude | (a) only Claude Code's files; (b) Switch's own, with Claude's as the fallback | **Owner chose (b), 2026-12-20, as an exception to the freeze on new features.** A global `AGENTS.md` and a `skills` folder in Switch's settings folder, and a project's `.agents/skills`. Project instructions go up to 64 KiB, the global file has 32 KiB of its own. The tab says what was cut, and files over 16 KiB are pointed out to the user and the agent, since they grow unnoticed. The review of #170 (2026-12-20): a project's file is read where it really is and is not sent when it leads out of the project or to a private file; the files chosen in Settings may be links. |

## 9. Not checked

- Nothing was compiled or run. Every day count is an estimate from reading.
- oi-kit's `steer.rs`, `subagent.rs`, `compaction/`, `skills/` and `mcp/` were read at their
  module comments, public types and the README, not line by line. The README says the extension
  manager "still lives in Goose", while `mcp/mod.rs` at the same commit describes a runtime with
  slots, leases and transports. Which is current decides whether A3 is 5 days or 8.
- Whether oi-kit's subagent step fits nested agents and asks from a child was not traced.
- Codex's `command_safety` was listed and its file names read; its dependencies on other Codex
  crates were not followed. `execpolicy`, `windows-sandbox-rs` and `git-utils` were not read.
- How `C/transcript` and `Handover::read` treat Claude Code's sidechain, compaction and rewind
  records was not read. A1, L1 and S3 each start by reading it.
- OpenCode's own feature list was taken from this repository only (what Switch uses), not from
  OpenCode's source or documentation. Features Switch never shows are not in section 3.
- Whether OpenCode's server API returns enough of an old session to import it whole (L4), and
  whether tool results survive, was not recorded.
- Which pane controls need a native answer beyond those named in `Command` and `Status` (N7 traces
  them for M1).
- Whether endpoints the owner uses list models at `/models` and report reasoning effort levels.
