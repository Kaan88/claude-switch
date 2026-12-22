# Research: where it ended

> **Status (2026-12-22): closed.** The one item under "What to do" is built (the handover offer after a
> long idle, merged 2026-12-14, #63), and so is the handover-pair cleanup (0.1.24). The rest of this page
> is as written on 2026-12-14.

Read this page first. The folders below hold five studies (2026-12-13/14) on Claude plan usage and on Magic Context. They are kept as background; this page is what came out of them (owner, 2026-12-14).

## What to do

One item, in `docs/TODO.md`:

1. **A handover offer after a long idle.** A big tab that is used again after more than an hour rewrites its whole context to the cache. Measured on the owner's transcripts, this is 3.5–4.2% of all usage, about 70% of it saveable. The handover must come from the transcript alone, not from an agent's note.

## Already done

- Prompt suggestions and away summaries are off in all four accounts. JSON Chat leaves its suggestions off.
- Bash output is capped by Claude Code (30,000 characters), and large web pages stay inside web-fetch subagents.
- Automatic compaction is off in Switch's tabs, and the rollover replaces it.
- The Fable `-p` workers, the costliest headless use, stopped on 2026-12-12.
- Subagent delegation stays the owner's own instruction, with no Switch setting.

## Dropped, and why

| Idea | Why not |
|---|---|
| Measuring headless against terminal Chat | GitHub reports and the Fable workers already show headless costs more. JSON Chat is about 4% of usage, and the terminal engine is the default. |
| Trimming tool output | Only whole-file Reads in main sessions are large (2,256 over 40K characters in 14 days). A lower limit makes the agent page through the file, and each extra call re-reads the context. Independent benchmarks found trimming tools raised cost. |
| Memory plugins | Successors re-read little after a handover (median 0 Read tokens in the first 20 calls). |
| Magic Context, Thalamus and other request-rewriting proxies | On a subscription they must hold the claude.ai login and rewrite every request, which the terms forbid. |
| Code Mode | Saves on bulk MCP or data jobs only, and costs more on ordinary file work. |
| Overhead switches | Already off (above). |
| Moving the rollover point (250K against 400K) | Worth 3–7% only if cache reads count against the plan, about −3% if not. Settling that needs a controlled test; the owner scrapped it (2026-12-14), so the point stays where the owner sets it. |

## Optional, for handover quality rather than usage

From the Magic Context comparison ([`magic-context/README.md`](magic-context/README.md), "Suggestions"), not usage savings:
- carry decisions and standing instructions forward word for word;
- a short tail of the last tool results in the note;
- a command that prints a range of an old transcript;
- summarising in the background as the session goes;
- checking the merged summary before it is used.

The handover-pair cleanup decided on 2026-12-14 is in `docs/TODO.md`.

## The studies

- [`plan-usage/`](plan-usage/README.md): the main study with measurements on the owner's transcripts, Astra's study, and z.ai's study with its review.
- [`magic-context/`](magic-context/README.md): three studies of Magic Context, and the comparison.
