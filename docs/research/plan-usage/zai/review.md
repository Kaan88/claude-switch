# Review of z.ai's plan-usage study (2026-12-14)

[`zai-study-2026-12-14.pdf`](zai-study-2026-12-14.pdf) is a third study of the same questions, kept as delivered (39 pages). It read Switch's public repository at `c54794b2` and published sources. It took no measurements of its own. This note compares it with the main study ([`../study-2026-12-14.md`](../study-2026-12-14.md)), which measured the owner's transcripts. **Nothing in the main study's ranking changes.** One small idea is new.

## Where it agrees

- Anthropic publishes no plan weights. The API price list is the proxy, and its price table matches the main study's.
- Measure first: its "usage ledger" (raw usage fields plus the coefficients, numbers only, never conversation text, calibrated against the usage bars) is the main study's #1.
- Hand over when the cache is cold (main study #4).
- No request-rewriting proxies, no automatic account hopping, and window planning only as a display.
- Memory plugins would save little. Cache-busting is worth a warning, not a feature.

## Where it is wrong or contradicted by the owner's data

1. **Tool-output trimming as the top feature (25–35%).** This rests on one Reddit post ("98.7% of what piles up is tool output") and a model that assumes 4K of tool output per turn, halved, with no retries.
   - The owner's transcripts say tool output is about 22% of the tokens written to the cache, and results above 5K tokens are 26% of that. Capping them is worth **1.5–3%**.
   - Claude Code already spills a Bash result over 30,000 characters to a file.
   - The independent benchmarks (JetBrains, Weinberger and Hozez) found trimming *raised* cost through retries.
   - It stays at #9.
2. **"Keep 400K; a rollover pays only if many turns remain."** Its break-even treats each rollover as a one-off with few turns left. But the work goes on after a handover: 88% of the owner's calls come less than 60 s after the previous one, and a session that reaches 400K has hundreds of calls.
   - With that many turns, its own Table 5 favours rolling over earlier. At 400K, r = 0.1 and 20 turns left, a rollover nets +375K.
   - The main study's steady-state model (an optimum of 155–210K if cache reads count) stands, pending the calibration in #1 and the trial in #5.
3. **Its idle rollover would cost what it means to save.** It proposes reusing the in-place handover path, which first asks the agent for a note.
   - On a cold cache that note is a request on the whole context, so it pays the full rewrite (Astra's correction, main study §3.2). A cold handover must use the transcript-only summary or a note that already exists.
   - Its 5–20% estimate compares with a measured **2–3%**: 567 cold resumes made up 3.5–4.2% of all usage, of which about 70% is saveable.
4. **"Switch moves between accounts when one hits its limit."** It doesn't. At a limit, Switch waits for the reset and continues in the same account (DESIGN.md, "Claude Code's own continue first"); moving to another account is the user's choice. Its terms conclusion (no automatic hopping) is the main study's too.
5. **Summary cost.** It assumes a 25K-token Haiku summary on the plan. The owner's summary writer is DeepSeek Flash through OpenCode, which is off the plan (H3 in the main study).
6. **Fixed overhead.** Its 70K floor is one Reddit user's setup. The owner's first call has a median context of 32.7K, 28K of it the cached shared prefix.
7. **It misses the largest measured items:**
   - subagents, about half of all usage, and the per-tab "Subagents run on" setting (#2), which it mentions only in passing;
   - the possible headless Chat premium (#3);
   - Code Mode (#8);
   - Max's monthly API credits.

## Unsettled, as in the main study

- **Whether `PostToolUse` `updatedToolOutput` replaces built-in tools' results.** It cites issue #32105 (MCP only?); the main study read the hooks page as covering both. Check on the installed Claude Code version before building #9.
- **Its single-source claims are labelled as such:** a weekly limit that resets every 72 hours (one gist), and the 6 May 2026 doubling of five-hour limits (a third-party guide). The owner's accounts show fixed weekly reset times in Switch's saved readings.

## New

- **A transcript-range command** (`claude-switch transcript --session <id> --turns a..b`, read-only, bounded output). 40 of the owner's 88 successors read the old transcript (224 tool calls, docs/TODO.md), each time through grep or reads of a large JSONL. A bounded range read could make those lookups smaller. Its saving is unmeasured and probably small, about the size of #10.
- **A short tail of the last tool results in the handover note.** The main study measured re-reading after a handover as small (median 0 Read tokens and about 7K of shell output in the first 20 calls), so this is optional.
