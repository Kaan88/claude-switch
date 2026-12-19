# Native agent: carrying on from the desktop

Written 2026-12-19 for the owner, to pick the native agent up on his own PC. Where each roadmap
item stands is in [NATIVE-AGENT-ROADMAP.md](NATIVE-AGENT-ROADMAP.md), section 1. How the tab works
for a user is in [NATIVE-AGENT.md](NATIVE-AGENT.md). Nothing is released or tagged.

## Prompt to paste into a new session

```text
Continue the native Rust agent in Claude Switch (this repository). Read, in order:
docs/NATIVE-AGENT-HANDOFF.md, docs/NATIVE-AGENT-ROADMAP.md (section 1 says where each item
stands), docs/NATIVE-AGENT-PLAN.md, docs/TODO.md (its working rules), CLAUDE.md and AGENTS.md.

Rules: one item per branch; short plain commit messages; merge only when CI is green on Windows,
Ubuntu and macOS; a bug found on the way goes into docs/TODO.md, not into the branch; new git
dependencies are audited in tools/write-third-party-notices.ps1; commit and push often. No release,
no tag, no version bump: releases are my call after the Fable review. The API key and any tokens
never go into config.json, logs, error text or saved tab rows. OpenCode stays the default and stays
in the code until I say native tabs work as well or better.

This machine is my PC, so start with the checks in the handoff's "Needs this PC" list, one at a
time, and tell me what each shows. Then carry on with M6 (sandbox with auto mode) where its branch
left off. Ask me before any decision the roadmap leaves open, with your suggested pick.
```

## Where it stands

- **Merged into `main`:** M1 (N0 to N9), M2, M3, M4 and M5, each item merged in order with its
  own merge commit, after CI passed on all three systems for the whole set.
- **Building:** M6's sandbox with auto mode, on `native/m6-sandbox`.
- **Not started:** M6's headless binary.
- **Waits on the owner:** making native tabs the default and removing the OpenCode chat backend
  (E7).

## Needs this PC

Each was built and tested on a Linux cloud machine with stand-ins; this PC is the real test.

1. **Memory numbers (N9, then L8):** the steps are in `NATIVE-AGENT-PLAN.md`, section 7:
   `./tools/agent-mem.ps1 -Name claude-switch -Label baseline -Seconds 120`, then a native tab and
   an OpenCode tab on `tools/agent-mem/task.md`. Targets: +60 MB for a native tab, +25 MB idle.
   Fill the table in section 7. L8 repeats it with subagents and an MCP server running.
2. **ChatGPT sign-in (A9):** Settings › Native agent › "Sign in with ChatGPT".
   It listens on `127.0.0.1` on a free port and asks OpenAI to come back to
   `http://127.0.0.1:<port>/auth/callback`. OpenAI's docs did not name the address it expects, so if
   the browser fails on the way back, the fixed address (Codex uses port 1455) is the first thing to
   try in `crates/agent/src/chatgpt.rs`. Then one turn, to see the Responses format against the real
   service.
3. **Browser (A6):** Browse from Settings › Native agent › MCP servers (or import OpenCode's config, which
   already runs it as `browse`), with the Chrome extension and the Firefox add-on (Firefox 140+;
   reload it after each Firefox restart). `browse.exe` is unsigned, so Smart App Control may block it.
4. **Workers bridge (A5):** start a workers job from a native tab and check its card in the Agents
   tab.
5. **OpenCode history (L4):** `opencode serve --port 4096`, then
   `cargo run -p claude-switch-agent --example convert_opencode` (dry run: it lists what it would
   write), then the same with `-- --write`. A second run skips what is already written. Set
   `OPENCODE_SERVER_PASSWORD` if the server asks for one.
6. **Sandbox (M6, once built):** Windows needs a one-time elevated setup for Codex's
   `windows-sandbox-rs`; its branch says how.

## Settings to set

- **Settings › Native agent › Wait for a cold cache:** the gateway's idle time, 30 minutes now. Once
  claude-workers #55 lands and keeps session conversations for an hour, set 55.
- **Settings › Handovers:** the handover point (400K for the owner) is also the native compaction
  cap; "continue in the same session" makes native tabs compact rather than hand over.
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
| #54 | Keep Codex (and optionally agy) conversations warm across user turns | open |
| #55 | Keep session conversations idle for the agent's cache life, not `--followup-timeout` | open |

## Decisions taken (2026-12-19)

| | Decision |
|---|---|
| Plan D1 to D10 | All as Fable picked: oi-kit pinned exactly, Claude Code's record shape for history, key in the credential store, shell tool named Bash, +60 / +25 MB targets, context window from oi-kit with a Settings override, GPT via Chat Completions, Claude via Anthropic Messages through the gateway |
| E0 | Go on without waiting for the memory numbers |
| E1 | Undo from copies of edited files (commands' changes are not undone) |
| E2 | Compaction on Switch's own handover writer and handover model, plus an "Errors and fixes" field |
| E3 | Always saves command prefixes and path patterns, plus a per-tab switch for edits in the folder; no allow-all for commands |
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

## Known gaps

- A background shell has no Stop button in the Shells panel.
- A native tab cannot pick an agent for itself (it would change the system prompt and restart the
  gateway's kept process).
- Gateway model names such as `sonnet[1m]` are not in oi-kit's price list, so cost shows "unknown".
- Switch's transcript reader does not read the undo `replace` record, so a list row's first prompt
  can be one that was undone.
- The wiki (a separate repository) was not updated.
- More in `docs/TODO.md`.
