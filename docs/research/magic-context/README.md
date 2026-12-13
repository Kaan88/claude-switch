# Magic Context and Switch compact: research and suggestions

Recorded 2026-12-14. Three independent studies of whether Switch can use [Magic Context](https://github.com/cortexkit/magic-context) (CortexKit's context manager for OpenCode and pi) for its Claude Code sessions, and which of its ideas could improve Switch's own compact (handover and rollover):

| File | By | Read at |
|---|---|---|
| [claude-study-2026-12-13.md](claude-study-2026-12-13.md) | Claude (this repo's agent) | Magic Context `06ee1f10` (0.49.138), Switch `c2bded42` |
| [zai-study-2026-12-14.md](zai-study-2026-12-14.md) | z.ai | Magic Context `3d8d306` (0.49.139), Thalamus `ab61562`, Switch `6758021` |
| [chatgpt-study-2026-12-14.md](chatgpt-study-2026-12-14.md) | ChatGPT | Magic Context `85f5b007` (0.49.138), Thalamus `ab61562d`, Switch `ab888625` |

The studies are kept as delivered; this page is the comparison, one check made afterwards, and the suggestions that came out of it. Nothing here is decided or scheduled.

## Where all three agree

- **Magic Context cannot run inside a normal Claude Code session.** Claude Code has no way for a plugin to rewrite the earlier messages of a request. The only working route is CortexKit's **Thalamus**: Claude Code headless (`claude -p`) with built-in tools off (`--tools ""`), no user or project settings, CLAUDE.md or skills, every request sent through a loopback proxy (`ANTHROPIC_BASE_URL`) that rebuilds it, compaction faked with a marker `/compact`, and exact Claude Code releases only (2.1.346, 2.1.341 for rollback). Thalamus is alpha. Watch it; do not build on it.
- **Not in terminal tabs.** A proxy there would change what the terminal tab is (the user's own interactive Claude Code) and the screen would no longer match what the model sees.
- **Start with two things:** put Magic Context's project memories into Switch's handover, and make an OpenCode tab with Magic Context a first-class target for long-running work (Switch already has "In OpenCode"). Pi second, after OpenCode.
- **Switch's best direct borrow is Magic Context's historian idea:** summarise finished parts of the transcript in the background, so a rollover does not summarise everything from scratch.

## Where they differ, and what was found later

1. **Claude Code's plugin "mods" surface** (z.ai). Newer than the first study: a plugin can strip what Claude Code injects into requests (`prompt.attachment`, `prompt.context`, `prompt.compose`), rewrite a typed prompt, see each model request before it goes out (`turn.step`), and answer Claude Code's own compaction with its own content (`session.compact`; Thalamus does exactly this). It still cannot rewrite earlier messages, so the proxy stays necessary for real Magic Context. The first study's "PreCompact can block but not replace the summary" is out of date: compaction can be replaced through a mod. Not yet checked against the mods documentation here.
2. **Magic Context's Claude Code support is not released.** Checked afterwards in Magic Context's own `ARCHITECTURE.md` and `docs/architecture/rust-module.md` (2026-12-14): the Rust module `ck-mc` runs in CortexKit's daemon (subc) and "serves Claude Code through the Thalamus proxy"; the runner-hosted sessions it needs come with the 0.50 line (branch `mode3-clean`), not in the published 0.49 packages, and "THALAMUS is the llm-runner for every harness we don't maintain (OpenCode, Pi, Claude Code)". So it is the Thalamus route, not an easier one. ChatGPT treats it as available now; z.ai's reading is the accurate one.
3. **Magic Context's tools as MCP tools.** `ck-mc` offers `ctx_memory`, `ctx_search`, `ctx_expand`, `ctx_note` and `ctx_reduce` to Claude Code as MCP tools. If they can be served without the Thalamus proxy (against the daemon alone), Switch could give its normal Claude Code tabs Magic Context's project memory and search with no proxy and no change to how Claude Code runs: no in-session shrinking, but handovers that stop forgetting. Open question; both outside studies say the tools are served through Thalamus's own MCP server.
4. **Reading Magic Context's memories.** ChatGPT: do not read its SQLite database; use its memory tools or the Rust service (which needs the daemon and the 0.50 line). z.ai: read `context.db` read-only and leave the section out when anything is off (missing, locked, a newer schema); Magic Context's own dashboard reads it that way. Reading read-only and failing soft is the practical choice until an official interface exists.
5. **Feeding Switch's transcripts to the historian** (ChatGPT's phase 1). z.ai: there is no public import for another app's transcript today; the options are a hidden OpenCode + Magic Context session per project that Switch prompts, or asking CortexKit for an import and render entry point.
6. **Accounts and terms.** Both: setting only `ANTHROPIC_BASE_URL`, with the user's own subscription login still active, is a documented configuration (code.claude.com/docs/en/gateways). Anthropic's compliance page forbids third-party developers to "collect, store, or intermediate Claude.ai credentials or session tokens", which is what Thalamus's token vault does; do not ship anything like it. ChatGPT is stricter: ask Anthropic in writing before any proxy for subscription accounts, and prefer API keys for that path. z.ai: since Claude Code 2.1.196, Remote Control is off when `ANTHROPIC_BASE_URL` points elsewhere.
7. **Corrections about Switch** (z.ai): the default summary writer is Haiku on the session's own account and OpenCode is the user's choice; the default rollover point is 250K tokens (400K is one setting); whether automatic handover covers Chat (JSON) tabs was not confirmed by either study.

## On running Magic Context "directly"

- **In Switch's Claude Code tabs:** only through Thalamus or a copy of it, with the costs above. Not now.
- **As a tab type:** yes. An OpenCode tab (later a pi tab) with Magic Context on is Magic Context at full strength, with sessions that never need a handover. It does not run on a Claude subscription: a third-party harness may not use subscription logins.

## Suggestions: Magic Context's ideas inside Switch compact, small changes only

From Claude, 2026-12-14, after reading the three studies. Each keeps Switch's handover as it is and changes one part of it.

1. **Summarise in the background as the session goes** (the historian idea). Today a rollover re-reads and re-summarises the whole transcript (hundreds of thousands of tokens), and again on each retry. When a 60K-character part of the transcript is finished, summarise it in the background and keep the result beside the session, keyed by transcript offset; at rollover summarise only the tail since the last kept part and merge (the summary is already made part by part and merged in a tree in `compact.rs`). Same model, same data, the same consent checks (their wording must cover "while you work"). Rollover gets faster and cheaper. Effort: medium-small.
2. **Hand over when the prompt cache is cold anyway** (Magic Context lands its changes on a request that rebuilds the cache anyway). When the session has been idle longer than the cache lasts (5 minutes or 1 hour), the next turn starts cold regardless, so a rollover then costs nothing extra. Prefer such moments inside the rollover window. Effort: small, a timing rule in the watcher.
3. **Carry durable facts forward instead of summarising them again** (Magic Context keeps memories apart from history). In a chain of rollovers the previous handover is summarised again each time, and standing instructions and decisions can fade by the third or fourth. Copy the previous handover's decisions and standing instructions into the next word for word; the summariser only adds or retires entries. Effort: small.
4. **Keep a short verbatim tail of tool work** (Magic Context never summarises the most recent history). The handover keeps the last 6 assistant turns but no tool results, so the new session has lost what it was just looking at. Add the last few tool calls with a short slice of each result (for example the last 5, 1-2K characters each). Effort: small.
5. **Tell the new session how to fetch exact old text** (Magic Context's `ctx_expand`). The handover names the old transcript, but a multi-MB JSONL file is hard to search. Give each summarised part its turn or line range, and maybe a `claude-switch transcript --session <id> --turns a..b` command that prints those turns cleanly. Effort: small for ranges, small-medium for the command.
6. **Check the summary before using it** (Magic Context validates every historian run and redoes the last piece). Today only an empty summary is refused. Also refuse a merged summary that lost a part or its fields, and redo only that part. Effort: small.

Suggested order: 3 and 4 first (cheap, better handovers at once), then 1 (the real fix for slow and repeated rollovers); 2, 5 and 6 when convenient.

Not worth it now: the four detail tiers with importance scores, the dreamer that maintains memories, and dropping old messages inside a Claude Code session (not possible without the proxy).

## Larger options, for later

In the outside studies' order of preference: (a) Magic Context memories in the handover (read-only, fail-soft); (b) a first-class OpenCode + Magic Context tab, reached from "In OpenCode"; (c) answering Claude Code's own compaction with Switch's summary through a mod (`session.compact`), which would keep the session id: check the mods documentation first; (d) Magic Context's MCP tools in Claude Code tabs (point 3 under "Where they differ"), if they run without Thalamus; (e) a Switch adapter to `ck-mc` once the 0.50 contracts ship; (f) watch Thalamus and Magic Context 0.50; do not clone the proxy, write to `context.db`, or hold login tokens.
