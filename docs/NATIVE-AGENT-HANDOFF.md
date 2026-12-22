# Native agent: carrying on from the desktop

Written 2026-12-19 for the owner, to pick the native agent up on his own PC; brought up to date
2026-12-22. Where each roadmap item stands, and what is left, is in
[NATIVE-AGENT-ROADMAP.md](NATIVE-AGENT-ROADMAP.md), section 1. How the tab works for a user is in
[NATIVE-AGENT.md](NATIVE-AGENT.md). No released version has native tabs: 0.1.29, the last one, came
before them.

## Prompt to paste into a new session

```text
Continue the native Rust agent in Claude Switch (this repository). Read, in order:
docs/NATIVE-AGENT-HANDOFF.md, docs/NATIVE-AGENT-ROADMAP.md (section 1 says where each item
stands), docs/NATIVE-AGENT-PLAN.md, docs/TODO.md (its working rules), CLAUDE.md and AGENTS.md.

Rules: one item per branch; short plain commit messages; merge only when CI is green on Windows,
Ubuntu and macOS; a bug found on the way goes into docs/TODO.md, not into the branch; new git
dependencies are audited in tools/write-third-party-notices.ps1; commit and push often. No release,
no tag, no version bump: releases are my call. The API key and any tokens never go into config.json,
logs, error text or saved tab rows. OpenCode tabs stay as they are, and in the code, until I say
native tabs work as well or better. Windows auto mode stays locked until I approve it.

This machine is my PC, so start with the checks in the handoff's "Needs this PC" list, one at a
time, and tell me what each shows. Then take the next item of "What is left" in the roadmap, after
checking that no open branch has it. Ask me before any decision the roadmap leaves open, with your suggested pick.
```

## Where it stands

- **Merged into `main`:** M1 to M5, M6's sandbox on Linux and macOS, the fixes from the Fable
  review below, and the features added since: every provider, goals, background work that wakes the
  agent, forks, worktrees, side questions, Switch's own instructions and skills. The roadmap names
  the pull request of each, up to #187.
- **Permission modes:** a new tab opens in Open mode (owner, 2026-12-22): most calls run without a
  card. Ask, Edits and Sandbox are in the tab's menu.
- **Windows sandbox:** [MXC ProcessContainer](NATIVE-WINDOWS-SANDBOX.md), built and locked until its
  tests pass in the VM and the owner approves it.
- **Built, not shipped:** M6's headless binary, `claude-switch-headless`
  ([NATIVE-AGENT-HEADLESS.md](NATIVE-AGENT-HEADLESS.md)). Left: a run against a real model, the
  bridge's side in claude-workers, and the owner's word on putting it in a release.
- **Waits on the owner:** a release with native tabs, making them the default, and removing the
  OpenCode chat backend (E7).

## Needs this PC

Each was built and tested on a Linux cloud machine with stand-ins; this PC is the real test.

1. **Memory numbers (N9, then L8):** the steps are in `NATIVE-AGENT-PLAN.md`, section 7:
   `./tools/agent-mem.ps1 -Name claude-switch -Label baseline -Seconds 120`, then a native tab and
   an OpenCode tab on `tools/agent-mem/task.md`. Targets: +60 MB for a native tab, +25 MB idle.
   Fill the table in section 7. L8 repeats it with subagents and an MCP server running.
2. **ChatGPT sign-in (A9):** Settings › Native agent › "Sign in with ChatGPT".
   It listens on `127.0.0.1` on a free port and asks OpenAI to come back to
   `http://127.0.0.1:<port>/auth/callback`, as OpenAI's docs ask. Run
   `cargo run -p claude-switch-agent --example chatgpt_signin` first: it checks the sign-in, two turns,
   a refresh and the sign-out against the real service (`NATIVE-CHATGPT-SIGNIN.md`).
3. **Browser (A6):** Browse from Settings › Native agent › MCP servers (or import OpenCode's config, which
   already runs it as `browse`), with the Chrome extension and the Firefox add-on (Firefox 140+;
   reload it after each Firefox restart). `browse.exe` is unsigned, so Smart App Control may block it.
4. **Workers bridge (A5):** start a workers job from a native tab and check its card in the Agents
   tab.
5. **OpenCode history (L4):** `opencode serve --port 4096`, then
   `cargo run -p claude-switch-agent --example convert_opencode` (dry run: it lists what it would
   write), then the same with `-- --write`. A second run skips what is already written. Set
   `OPENCODE_SERVER_PASSWORD` if the server asks for one.
   Magic Context's cost, the same way: `cargo run -p claude-switch-agent --example opencode_usage`
   compares sessions with and without it (calls, input, cache writes and reads, output, its own
   runs from its `context.db`), read only; `-- --since YYYY-MM-DD` narrows it.
6. **Sandbox mode, or auto mode (M6):** on Linux and macOS, the tab menu's "Sandbox: commands run
   sandboxed without asking", and "Allow network access". On Linux it needs kernel 6.2 or later.
   On Windows only the availability probe is approved on the owner's PC. Run MXC tests on a
   disposable VM or a hosted Windows runner. No elevated setup is needed.

## Settings to set

- **Settings › Native agent › each endpoint's Wait for a cold cache:** the wait is each endpoint's
  own now, under the endpoint beside its key, not one value at the bottom of the page. On
  "Default (N minutes)" it follows the format: 55 for Anthropic, 28 for OpenAI-compatible (Codex),
  30 for a ChatGPT sign-in. All three are estimates set just before the gateway lets an idle
  conversation go: claude-workers #55 is closed (PR #56: 59 minutes for Claude) and #54's Codex
  part is done (PR #57: 30 minutes, so a GPT tab lands early too). There is nothing to set unless
  your gateway differs. A Responses endpoint with an API key never lands early and has no row. A
  single wait saved before was taken over by every endpoint and leaves the file at the first save:
  one that shows 55 or 60 minutes on an OpenAI-compatible endpoint keeps that until you choose
  Default.
- **Settings › Handovers:** the handover point (400K for the owner) is also the native compaction cap. "Where it
  continues" is for Claude tabs only: a native tab always compacts in the same session, quietly, whatever it says.
- **SearXNG:** its `settings.yml` must list `json` under `search.formats`, or WebSearch is refused
  with 403. Add it under Settings › Native agent › Web search.
- **Gateway:** run it with the session header honoured (claude-workers #53, merged). After #55, the
  new idle setting replaces `--followup-timeout` for session conversations.

## Gateway issues (Kaan88/claude-workers)

| | Issue | State |
|---|---|---|
| #46 | Choose the Claude login per request | closed |
| #47 | Each model's context window in `/v1/models` | closed |
| #48 | Continue the same CLI session across a conversation's user turns | closed (#53) |
| #49 | Per-response usage and Codex's own failures | closed |
| #54 | Keep Codex (and optionally agy) conversations warm across user turns | Codex part done by #57, the agy part released in 0.8.5; native tabs do not benefit from the agy part yet (NATIVE-AGENT.md, "Through claude-workers' gateway") |
| #55 | Keep session conversations idle for the agent's cache life, not `--followup-timeout` | closed (#56) |

## Decisions taken (2026-12-19)

| | Decision |
|---|---|
| Plan D1 to D10 | All as Fable picked: oi-kit pinned exactly, Claude Code's record shape for history, key in the credential store, shell tool named Bash, +60 / +25 MB targets, context window from oi-kit with a Settings override, GPT via Chat Completions, Claude via Anthropic Messages through the gateway |
| E0 | Go on without waiting for the memory numbers |
| E1 | Undo from copies of edited files (commands' changes are not undone) |
| E2 | Compaction on Switch's own handover writer and handover model, plus an "Errors and fixes" field |
| E3 | Always saves command prefixes and path patterns, plus a per-tab switch for edits in the folder; no allow-all for commands. In tabs, Open mode replaced the last part (owner, 2026-12-22); the headless binary keeps it |
| E4 | Commands, agents and skills from Claude Code's folders |
| E5 | Switch's own MCP list, one-time import from OpenCode, a project's `.mcp.json` per server once allowed |
| E6 | No import feature; a one-off converter |
| E7 | OpenCode stays until native tabs work as well or better |
| E8 | Built-in WebSearch, SearXNG first, other providers addable |
| E9 | Tokens and an estimated cost |
| E10 | Subagents on the tab's model, 4 at once by default, adjustable; a call or agent file can pick another model |
| E11 | Sandbox with an auto mode inside it |
| E12 | M3 before M4 |
| Added | Browser (OpenCode Browse) in M4; ChatGPT sign-in in M4 |

## Fable review before the handoff (2026-12-19)

Four Fable reviewers read the critical parts at `9b85ecdf`. What they found, and what was done:

**Fixed** (each on its own branch, merged in order after CI passed on all three systems):

| Area | Finding | Fix |
|---|---|---|
| Sandbox | `outside_sandbox: "true"` (a string) was read differently by the decision and the run, so it ran unasked and unsandboxed | One reader for both; a doubtful value asks |
| Sandbox | The run read the rules again, so a call allowed by auto mode could run unsandboxed after a Settings change; and a Settings change turned auto mode off | A call allowed only by auto mode is noted by id and runs sandboxed or not at all; the window keeps auto mode through changes |
| Sandbox | macOS could reach outside through Apple Events and Launch Services; all of `/dev` was writable; truncating was not covered on older Linux; non-IP sockets passed | Denied in the profile; only the needed devices; Landlock ABI 3 required; only Unix sockets allowed; with ABI 6, abstract sockets and signals are scoped |
| Sandbox | Programs that reach a local service (systemd-run, D-Bus, launchctl, osascript, docker, kill and others) escaped through Unix sockets | They ask, even in auto mode |
| Rules | Write and Edit could leave the folder through `link/..`, a link made in the same step, or a dangling link | Paths resolved by the system; `..` only in the part that exists; checked again just before writing |
| Rules | A rule for `git status` also covered `./git status` or `C:\x\git.cmd status` | A bare name matches a bare name only |
| Rules | "Always" saved too much (`find`, `timeout`, `git -C x`, `cargo +nightly`) and unescaped globs where `*` crossed folders | Whole commands for those; globs escaped, `*` stays in one folder |
| Credentials | Every tab had its own ChatGPT token holder, so a refresh in one tab broke the others | One sign-in per endpoint for the whole app; sign-out and a new sign-in end it everywhere |
| Credentials | Bash and MCP servers inherited key variables | They start without Claude Code's and Anthropic's variables and every key variable Switch knows |
| Credentials | A ChatGPT sign-in saved in pieces could be read half-written | Two generations; the count, written last, says which is current; one writer at a time |
| Credentials | Read, Grep and Glob could read Linux's key file | Switch's settings folder is never read; auto mode asks before a command names it |
| Credentials | Search keys could follow a redirect or travel over http; errors could show a URL | No redirects, https only with a key, errors without the URL |
| MCP | `/mcp allow` allowed whatever `.mcp.json` said later and never showed the command | `/mcp` shows the command; the entry is allowed only as shown; `.mcp.json` and `.claude/` edits always ask |
| MCP | A project server named `browse` got Browse's quiet tools | Quiet tools only for Settings' own list; SHA-256 marks |
| Undo | A failed or interrupted undo left files restored with no record | The plan is saved before any file changes; a file that cannot be put back is listed as kept |
| Undo | A hand edit between two undone turns was lost | Each turn must start where the one before ended, or the file is kept |
| Undo | A message sent another way than the usual send left a staged undo in place | Every send makes a staged undo final first |
| Compaction | Undo across a compaction left the model with no context | No undo to before a compaction, and no compaction while an undo waits. Since #174 undo works across summaries |
| Handover | A handover to a new session could drop a message sent while it was written | It continues only if the conversation is idle and unchanged, and tries again otherwise |
| Handover | A turned-down compaction stopped automatic compaction for the tab | It is tried again at the next idle |
| Handover | Summaries included undone turns and left out messages sent mid-turn | The `replace` record is read; mid-turn messages are unwrapped |
| Converter | A failure mid-run left a half session that a rerun skipped | Written beside, then linked into place without replacing |

**Checked and not a problem:** the gateway compares history after parsing it, without
`cache_control`, so oi-kit moving its cache markers does not restart the kept process.

**Fable follow-ups on `native/tool-upgrades`:**

- Subagents' Write and Edit calls share their parent turn's undo record.
- The session writer holds the session file lock on its writing handle. A model change transfers that handle.
- ChatGPT reports remote sign-out failures and bounds the callback request line. New endpoint
  names reject `/` and `#`, duplicate MCP prefixes are refused, Write keeps the BOM and CRLF,
  and undo removes unreferenced blobs. Reopening keeps the original date and branch in the prompt.

### Left, with the reason

- Landlock cannot limit changes to file mode or ownership by path. Blocking these operations
  everywhere broke package managers such as npm. Sandboxed commands can change the permissions
  of files the user owns outside the project. Landlock still blocks writes to those files'
  contents.

## Known gaps

- A background shell has no Stop button in the Shells panel.
- A native tab cannot pick an agent for itself (it would change the system prompt and restart the
  gateway's kept process).
- Gateway model names such as `sonnet[1m]` are not in oi-kit's price list, so cost shows "unknown".
- The wiki (a separate repository) was not updated.
- More in `docs/TODO.md`.
