# Workflows in native tabs

A workflow is a plan of steps that Switch runs in the background of a native tab. The agent writes
the plan as JSON and calls the `Workflow` tool with it; the engine (`crates/agent/src/workflows.rs`)
runs the steps, starts the agents the plan asks for, and gives the chat only the result of one step.
What the other steps gave stays out of the conversation and can be read on demand.

It is Switch's answer to Claude Code's dynamic workflows ("ultracode"), built to cost less: low
usage was a requirement, not an extra.

## What was looked at

**Claude Code** (its documentation, December 2026). The model writes a JavaScript script with
`agent()`, `pipeline()`, `parallel()` and `phase()`; a runtime runs it outside the conversation and
only the script's return value comes back.

- Good: the plan is code, so loops, branches and intermediate results cost the conversation
  nothing; a run can be paused, stopped and resumed with finished agents' results kept; agents of a
  fan-out share a prompt prefix, and all but the first are held until the first one's answer begins
  so that they read it from the cache.
- What costs usage: every agent is a full subagent with the whole system prompt and tool list; the
  script has no access to files or commands, so even "list the files" is an agent; agents read the
  files themselves, each in its own tool rounds. Its own documentation says a run "can use
  meaningfully more tokens" than the conversation would, and that with ultracode on "each request
  uses more tokens and takes longer".
- Rigid or loose: the size guideline (5, 10 or 50 agents) is advice to the model and the "large
  workflow" warning (25 agents, 1.5 million tokens) does not stop a run; the hard limits are 16
  agents at once by default and 1,000 agent calls per run. There is no token limit and no estimate
  before the start.

**Others.** Codex and Gemini CLI have subagents that the model itself starts and collects, as the
Task tool does here; Codex's documentation states that this "consume[s] more tokens than comparable
single-agent runs". Neither moves the plan out of the conversation.

## What was measured

One task on this repository: four source files of `crates/agent` (about 500 lines) with eight
faults planted, two in each; find them. Claude Haiku 5.5 at low effort through a saved gateway
endpoint, one run for each row, with the headless program. Tokens are what the session files
record.

| How | Model calls | Input, not cached | Input, cached | Output | Time | Faults found |
| :- | -: | -: | -: | -: | -: | -: |
| One chat, reading the files itself | 3 | 11,617 | 32,414 | 1,805 | 10 s | 6 of 8 |
| Task: one subagent for each file | 10 | 53,134 | 61,066 | 4,082 | 14 s | 7 of 8 |
| Lean agents, the file in the prompt, no tools (a prototype of the fan-out, without a chat) | 4 | 12,888 | 3,424 | 3,052 | 14 s | 8 of 8 |
| The Workflow tool, chat included | 7 | 16,706 | 35,337 | 2,471 | 10 s | 8 of 8 |

The last row is the tool as built. The chat asked for the plan's form, wrote a plan (a `read` step,
one agent for each file with no tools, and a `lines` step that merged their lines without a model)
and answered from the result. Of the row, the chat's three calls are 3,158 tokens not cached,
35,337 cached and 1,405 output; the four agents are 13,548 and 1,066, each in one request of 2,800
to 4,000 tokens: its file and a few lines. The engine's own count of the run, 14,614, is the
session files' to the token. The chat chose Claude Sonnet 5.6 at medium effort for its agents by
itself, so the agents' tokens in that row are a dearer model's; the plan's form now tells the
model not to name a stronger model than the chat's unasked, which no real run has tried yet.

What the rows say, and what they do not:

- Against **subagents** the workflow used under a third of the input (16,706 against 53,134
  tokens not read from a cache) and three fifths of the output, chat included. A Task child
  carries the tab's whole fixed part, about 10,000 tokens here (tools 6,000, instruction files
  3,000, the prompt 1,500) and far more in a chat with many MCP tools, and then reads its file in
  a second model call that sends all of it again.
- Against **one chat** it is not cheaper on a task this small: 16,706 against 11,617. The chat
  read four files in one step and paid for its fixed part once, mostly from the cache; a workflow
  adds the plan's form (about 1,500 tokens, once in a chat), the plan and the result. It starts to
  win when the material no longer fits one context comfortably, or when the per-item work is
  independent and wide; below that the tool's own description tells the model to leave it alone.
- "Faults found" is one run per row: the direction is plausible (an agent with one file and
  nothing else looks harder at it), the numbers are not a result.

**Getting the tool called took three tries**, each a real run, and that is a result too:

| Asked | The tool's description said | What the chat did |
| :- | :- | :- |
| "Review the four files … with a workflow: one agent per file, each file given to its agent already read" | "Use it only when the user asks for a workflow." | Read the four files, then started four Task subagents with a file pasted into each prompt: 62,398 tokens not cached, 43,259 cached, 10,076 output, 34 s. The dearest way of all. |
| The same | "… use this and not Task." | Read the four files and answered alone, as the chat of the first row did: 10,496 tokens not cached, 22,348 cached, 1,700 output, 8 s, 5 of 8 faults. |
| "Run a workflow to review the four files …: one agent per file, the workflow reads each file for its agent" | "… use this and not Task, and read no files for it yourself: its steps read them for its agents." | Called the tool: the last row above. |

Both misses began with the chat reading the files, after which a workflow has no point. The
request and the description both changed before the third try, so it does not say which of the
two did it. A small model at low effort is the hard case and the only one tried: not a stronger
model, not another provider's, and not a chat with **Workflows** on that is left to decide by
itself.

Each saving that could be isolated, with four agents and a shared part of about 10,700 tokens:

| Tried | Result |
| :- | :- |
| The shared part in the instructions, the first agent alone, then the rest | Measured: the three others read 10,732 tokens each from the cache and sent about 715 new ones; 13,596 tokens not cached in all. |
| The same, all four started at once | Measured: nothing was read from the cache; 45,786 tokens not cached. |
| The shared part at the head of the user message instead | Measured: never cached, alone or at once (this endpoint caches instructions and tools). |
| Only the tools a step needs | Measured: the fixed part is 10,787 tokens with everything, 2,976 with three reading tools and no instruction files, 1,565 with no tools. |
| The files given already read | Measured in the first table: one model call for an agent in place of two or three. |
| Steps without a model, the result filtered in code | In the first table's last row a `read` step gave the agents their files and a `lines` step merged their replies: no request for either. |

## The plan

Plain JSON, checked whole before anything runs (`workflows/plan.rs`).

```json
{"name": "review", "budget": {"agents": 6, "tokens": 150000},
 "steps": [
  {"id": "files", "glob": "crates/agent/src/tools/*.rs", "limit": 6},
  {"id": "src", "read": "files"},
  {"id": "review", "agents": {"each": "src", "model": "claude-haiku-5-5", "effort": "low",
     "prompt": "Find real bugs. One line each: HIGH or LOW, file:line, what is wrong.\n{{item}}"}},
  {"id": "high", "lines": {"from": "review", "match": "^HIGH", "unique": true}},
  {"id": "check", "if": "high", "agent": {"prompt": "Which of these are real?\n{{high}}\n\n{{src}}"}}
 ],
 "result": "check"}
```

- **Steps without a model:** `glob`, `grep` and `read` (through the tools' own code and checks),
  `list`, `text`, and `lines` (filter by pattern, drop doubles, sort, cut). They cost nothing.
  Paths come out relative to the chat's folder, which is shorter in every prompt and names an
  agent's row by its file; `read` takes paths or the hits of a `grep`, each file once. What a
  search left out (more hits than its limit, more files than Glob lists, a search that ran out of
  time) is a note of the run's result, so that part of the material is not taken for the whole.
  A step that has not ended after 135 seconds fails, and Stop ends the wait for it at once.
- **Steps with a model:** `agent` (one) and `agents` (one for each item of a list, at most `max`).
  Each takes `prompt`, and optionally `model`, `effort`, `tools` and `max_calls`.
- **Order and dependence:** steps run in order; a list of steps inside `steps` runs at the same
  time. `{{id}}` puts an earlier step's output into a prompt or text. `"if": "id"` and
  `"unless": "id"` run a step only when that step gave something, or nothing.
- **Loops:** `{"repeat": {"max": 3, "until": "id", "steps": [...]}}` runs its steps again until the
  named step gives nothing, five rounds at most, not nested.
- **Saved workflows:** `.claude/switch-workflows/NAME.json` in the project or the user's Claude
  folder, run with `{"saved": "NAME", "args": {...}}`; `{{arg.NAME}}` takes an argument.

The other calls of the tool: `{"help": true}` (the form above, with the endpoint's models and the
saved workflows), `{"plan": ..., "dry_run": true}` (checks, runs the steps without a model and says
what each agent step would start and cost), and `{"id": ..., "action": ...}` with `status`, `read`
(a step's whole output), `stop`, `pause` and `resume`.

## The engine

- **Lean agents.** An agent is a subagent with five lines of instructions in place of the tab's
  prompt, no instruction files, and only the tools its step names (none by default). It sees its
  prompt and nothing of the conversation. Task and Workflow are never among its tools.
- **Shared part first.** In an `agents` step, the lines before the one with `{{item}}` are what
  the agents share. From 4,000 characters (about the size from which providers cache a prefix)
  they go into the instructions, identical for every agent of the step; a shorter part stays in
  each agent's message, as written. From 16,000 characters the first agent runs alone until its
  first model call ends, and the others then read the shared part from the cache. (Claude Code
  releases them when the first answer begins; that was not measured here.)
- **One place for agents.** Workflow agents are the tab's subagents: they wait for the same places
  as Task children (`/subagents N`), count towards the tab's 1,000 model calls, and are listed and
  opened like them. A workflow runs at most `budget.parallel` of its own at once (4).
- **Quick runs answer in the call.** The call waits up to 30 seconds. A run that ends in that time
  is the call's result; a longer one goes on in the background and wakes the chat with a task
  notification when it ends, as a background subagent does. The result goes one way or the other,
  decided under one lock: never both, never neither.
- **Results.** The chat gets one line of what the run used, what failed, and the result step's
  output up to 8,000 characters; a reply is kept up to 24,000.
- **What a run is expected to take.** When a run starts, its plan runs once more beside it as a
  dry run does: the steps without a model find and read the same files, no agent starts, and each
  agent step is sized. The card shows the sum next to the limits as the least the run will take
  when it runs through ("expects 4 to 6 agents, 40.0k tokens or more": the agents found, the most
  the plan can start, the tokens). It is a lower bound because only what the agents are sure to
  send is counted: their messages, and their instructions and tools once for a step, since all
  but the first may read those from a cache. A reply and the rounds of a tool call are not
  counted (a limit and a dry run allow for them, and an agent may stay under that), a loop is
  counted for one round, a step that reads agents' replies is sized without them (with those an
  earlier run left, when the run goes on), a step whose items are replies counts no agents, and
  a step whose `if` or `unless` waits for a reply is not counted at all. It reads the files
  twice, asks no model, and neither the run nor Stop waits for it.

## Limits

Enforced in code, per workflow:

| Limit | Default | Most |
| :- | -: | -: |
| Agents started (`budget.agents`) | 6 | 24 |
| Tokens: input not read from a cache, plus output (`budget.tokens`) | 150,000 | 2,000,000 |
| Agents of one workflow at once (`budget.parallel`) | 4 | 16, and never more than the tab's subagent limit |
| Model calls of one agent (`max_calls`) | 8 | 300 |

A plan has at most 40 steps, a loop 5 rounds and a list 200 items; a `read` keeps 60,000 characters
of a file unless the step says otherwise.

- A plan that could start more agents than its limit is refused before it starts.
- Before an agent step starts, its cost is estimated from the size of what it sends; a step that
  does not fit what is left of the token limit is not started. Steps that run side by side share
  what is left: what one was sized at and has not used yet is not there for the next.
- A step sized above the whole limit ends the run too, and no resume helps there, since the limits
  start over and the step is still larger. The result says so and tells the model to send the plan
  again with a higher `budget.tokens`; the card has no **Resume**.
- Every model call of an agent is admitted before it is sent. When a call takes the run over its
  limit, no further agent starts and no agent makes another call; the calls under way end and
  their replies count, since they are paid for either way. The run then ends as **limit reached**
  with what it has. The most a run can overshoot is the calls in flight at that moment, and one
  more by an agent whose next call was admitted before its last counts were read.
- A model call that gives no token counts is taken for what its request holds that the same
  agent's request before it did not (at three characters a token), and 700 tokens for a reply.
  That is every tool result and every answer once, as they join the conversation. The part the
  two requests share from their start on is taken to be read from the provider's cache, as it is
  where the endpoint counts, and the limit counts no cache reads. An agent's first call counts
  whole, instructions and tools included, and so does the first after a summary or after anything
  else that changes the start of its request; a message replaced further on counts from there.
  The call is counted before the agent's next call is admitted and when the agent ends, also one
  that was stopped, was cut off by the run's end, or whose answer broke off after it had begun.
  A request that came to no answer at all is not counted, since nothing was paid for it: one the
  endpoint refused (the key, a rate or usage limit, a busy service, a conversation too long) or
  could not be reached for; the same holds for a summary request. The agent's calls before it
  still count. Counts that come later as one sum for several calls take the place of those
  estimates. So the limit also acts on an endpoint that
  counts nothing, or counts only with the last answer, and a long agent there costs about what it
  would with counts; the result says how much of the limit was counted this way.
- What this assumes: that the endpoint caches what it was sent and still has it at the agent's
  next call. Where it caches nothing, or an agent waits longer between two calls than the cache
  lives (a long command, an approval), the provider counts the conversation again and the run
  does not: the limit is then lenient by that much. A size also knows nothing of a reply longer
  than its 700 tokens. There the overshoot above holds for these sizes and not for what the
  provider counts.
- An agent's own summary (its conversation reached the compaction point) is a model call like any
  other of its calls: the run is asked before each request of the summary writer, and a run at its
  limit makes none. Its counts are the run's; a summary request that gives none is taken for its
  whole size and a reply, whether or not it reuses the cached conversation. It does not count
  against `max_calls`.
- The model's own `resume` goes on within what the limits have left, and is refused once the run
  ended at one. **Resume** on the card is the user's word and gives the run its limits again, so a
  run that was stopped or cut off with all its agents started goes on at the first click.
- A run the user stopped or paused on its card is the user's to let go on: the model's `resume`
  is refused, also after it stopped the paused run itself, and the result does not offer it.
  The same holds for the runs that end when the user stops the tab's subagents: the turn goes on
  there, so the model reads of their end at once.

What the tool adds to every request of every native chat: its name, description and schema, 624
characters with workflows off and 742 with them on. The endpoint counted about 310 tokens for the
first (a request with the tool against one without it: 290, measured with a description 71
characters shorter) and by that about 340 for the second, a schema being mostly marks. After a
chat's first request they are read from the cache. The plan's form, about 3,500 characters, is
sent only when the model asks for it, and counted about 1,500 tokens.

## States and what ends a run

A run is running, paused, done, failed, stopped, at its limit, or interrupted. All but done can go
on: agents whose prompt, model, effort and tools are unchanged keep their replies and are not run
again.

| What happens | Outcome |
| :- | :- |
| **Stop** (the user's) | Every run and its agents stop. Nothing is told to the model, and nothing starts until the user's next message. |
| Stop or pause on the card, or by the tool | That run stops, or starts no new agent; it can go on. A pause also holds the agents that were handed over and wait for one of the tab's subagent places: they show as waiting and start when the run goes on. After the card's Stop or Pause only **Resume** on the card goes on. A Stop that comes while the run ends at its limit ends it as stopped, and the chat is not woken. |
| The user stops the tab's subagents (where a model change or a handover waits for them) | Every run stops with them, each as by Stop on its card: the turn is not stopped, and only **Resume** on the card goes on. |
| The tab or the app closes, or crashes | The run is **interrupted**. Its state file has every finished reply, and in the reopened chat nothing runs by itself. **Resume** on the card goes on and tells the chat the result when it ends; otherwise the model hears with the next message that the run was cut off, and that it can go on if the user asks for that. Usage of agents cut off by a crash is not counted. |
| **Undo** of the turn that started it | The run ends and is taken out with its agents; Redo brings it back, stopped. When the undo becomes final its state file is deleted. |
| **Undo** of a later turn in which the run went on | That run ends as stopped and nobody is told. The run itself stays: its call is of the earlier turn. Its agents of the undone turn end with what they started in the background, also one that had finished and where the run itself was over. A background command carries the turn it was started in, so it is found after a model or effort change too, and one that an agent lists just after the undo is ended as it is listed. A run that the user lets go on while an undo is staged goes on in the last turn before it, so its agents are no work of the undone turn. |
| Another window had the chat and went on with the run | The window that takes the chat over reads the run from its file again, so it does not go on from an older copy and repeat finished agents. |
| A summary (`/compact`) while it runs | The run goes on, and its result is told after the summary. An automatic summary waits for it. |
| A model or effort change, a handover | Waits for the run, as for subagents; where the run is paused the notice says so, since a paused run does not finish by itself. The new session reads the run from its file. |
| An agent's request is refused or rate limited, or it ends without a reply | That agent gives nothing and is named in the result; the others count. If no agent of a step answers, the run fails and can go on later. |
| An agent wants more model calls than `max_calls` | The next call is not sent. The agent counts as failed, with what it had. |

## Files

- `<session>.agents/flow_<id>.json`: the plan, the state, what the limits counted, whether the
  user stopped or paused it, every finished agent's reply, and every agent that started (`seen`:
  its step, session, label and how it ended), so that the card has them all after a restart. A
  file from before `seen` was kept is read as before. Written at the start, when an agent starts
  or answers, and at the end.
- `<session>.agents/workflows-mode.json`: whether the user turned workflows on for the chat.
- The session file gets no new kind of record. The call and its result are an ordinary tool
  exchange, each agent a `native-child` record, and a background run an entry of the work ledger
  (`flow_<id>`), so that its end is told once.

An older Switch shows the call as a tool it does not know, lists the agents as subagents, ignores
the two files, and offers no Workflow tool; a run that was cut off is told to the model as
background work that was lost.

## Permissions

A plan is no way around the rules. A step without a model can only find, search and read, through
the same checks as the agent's own Read, Grep and Glob, and it never asks: a file that would need
the user's leave (a `.env` file, a private location such as a folder of keys) is refused with the
reason. A path outside the chat's folder is read as the agent's own Read reads it: that asks in no
mode. A plan has no step that runs a command or changes a file. Agents get tools only by name,
and every call they make goes through the tab's permission mode, rules, sandbox and cards exactly
as a Task child's does; an agent never has more rights than the chat. Their Write and Edit calls
are undone with the turn.

## In the tab

- The effort menu's last entry, **Workflows**, lets the agent start workflows by itself for this
  chat; the effort chip turns purple, as a Claude tab's does for Ultracode. Off (the default), the
  tool's description tells the model to use it when the user asks for a workflow and not
  otherwise. The change costs one uncached request, since the tool list is part of the cached
  prefix.
- The Agents tab lists a workflow as a card of the kind Claude tabs show for Claude Code's
  workflows (`view/agent_card.rs`, `view/chat/side/workflows.rs`: the same card, phase headings,
  agent rows and buttons, drawn by shared code). The card has the state, tokens against the limit,
  agents against the limit, and under them what the run is expected to take while it runs, else
  its id; opened, it shows the same expectation as two rows, every step with where it stands,
  each agent (a click opens its conversation), why the run ended, and **Pause**, **Resume** and
  **Stop**. A workflow's agents are listed only there, and the tab's count takes the run as one.
  That holds for every agent the run started: those of an earlier round of a loop, and those of a
  run that ended before it went on (one that failed, or whose reply was not kept), stay under
  their step, marked "earlier", each once.

## Choices that were rejected

- **A JavaScript script, as Claude Code has.** It needs an embedded interpreter (a large new
  dependency) and a sandbox for it, and a script can hide work in loops that no check sees before
  the start. A declarative plan can be read whole: the most agents it can start is known before it
  runs, which is what makes a hard limit and an estimate possible.
- **A small language of our own.** Models write JSON reliably and nothing else has to be taught;
  the whole form fits in 700 tokens.
- **Command steps.** A `run` step would need the approval cards and the sandbox outside a model's
  tool call. An agent with the Bash tool does the same under the existing rules.
- **Letting the model lift a limit.** A limit the model can reset by resuming is no limit.
- **Structured output with a schema.** Providers differ; a fixed line format and a `lines` step do
  the same job without a model and without retries.
- **Resuming by itself after a restart.** Nothing starts without the user in a reopened chat.

## Not built

- Waiting out a usage limit and going on by itself (Claude Code does this on its own plans): a
  rate-limited agent fails and the run can be resumed.
- Saving a run's plan as a saved workflow from the card; restarting or stopping a single agent.
- A view of a step's output in the window (the model can read it with the tool).
