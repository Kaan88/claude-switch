# The native agent without a window: `claude-switch-headless`

A command line program that runs one job of the native agent (`crates/agent`) for another program:
prompts come in as JSON lines on stdin, events go out as JSON lines on stdout, in the shape of
Claude Code's stream-json. It is meant as an engine for claude-workers' bridge, on Windows, Linux and
macOS, also where Claude Switch is not installed. Roadmap M6.

It is built and tested in CI. It is **not shipped**: not in an installer, a release or the release
workflow, until the owner says so. Build it with `cargo build --release -p claude-switch-headless`.

It is a package of its own (`bins/claude-switch-headless`), not a second program of `crates/agent`:
building the window never compiles it, it takes nothing of the window's, and the agent crate does not
have to depend on `claude-switch-core`, which it needs only for `--endpoint`.

## A job

```sh
export GATEWAY_KEY=...
claude-switch-headless --model 'sonnet[1m]' --effort high \
  --api-format anthropic --base-url http://gateway:8080 --api-key-env GATEWAY_KEY \
  --permission-mode acceptEdits --allowedTools 'Bash(cargo test:*)' 'Bash(git status:*)' \
  --timeout 3600
```

The job's folder is the folder it is started in. Then, on stdin:

```json
{"type":"user","uuid":"1b0e…","message":{"role":"user","content":"Fix the failing test."}}
```

`content` is text or a list of `text` and `image` blocks (pictures as base64). A message with a
picture is refused when the selected model does not support pictures. Other fields are ignored.

- A line that comes while a turn runs **steers** it: the model reads it between two steps. One that
  comes too late for that starts the next turn. When the turn fails, the lines that wait behind it are
  not sent, nor are those the job had already read from stdin, also when no other waits. Only after the limit of
  model calls, or an internal fault that ended just that turn, are they sent. The failed turn's result counts
  what was not sent in `unsent_user_messages` and names it in `unsent_user_message_uuids`, and each can be sent again with the same UUID.
  A line whose UUID was used before is refused with `duplicate_uuid` ahead of that result, and is not among them.
  The job reads a limited number of lines ahead, and what it had not read begins the next turn: the unsent
  UUIDs in the result tell which prompts to send again.
- After a turn the job waits for the next line. Once **stdin has closed** and the turn is over, it
  ends.
- A line that is not a user message ends the job with an error (exit code 2), also in the middle of a
  turn: a steering message is never lost without a word. Blank lines are skipped.

## Flags

A flag, or a value, that is not listed here is an error.

| Flag | |
|---|---|
| `--model ID` | Required, as the endpoint names it |
| `--effort` | `low`, `medium`, `high`, `xhigh` or `max`; without it, the provider's own default |
| `--api-format` | `anthropic`, `openai` (Chat Completions) or `responses` |
| `--base-url URL` | With or without `/v1` |
| `--api-key-env NAME` | The variable that holds the key |
| `--api-key-stdin` | The key is the first line of stdin, before the first prompt |
| `--endpoint NAME` | One of Claude Switch's saved endpoints, in place of the four above |
| `--context-window TOKENS` | The model's context window |
| `--resume ID` | Go on with a session (`session_id` of any event) |
| `--session-dir DIR` | Where sessions are kept |
| `--append-system-prompt TEXT` | Added at the end of the system prompt |
| `--no-instructions` | Leaves out the global and project instruction files and the project memory |
| `--no-settings` | Leaves out user settings, global instructions, project memory, and the user's skills and agent files. Not with `--endpoint` |
| `--permission-mode` | `dontAsk` (default), `acceptEdits`, `auto`; see below |
| `--sandbox-network` | With `auto`: commands may use the network |
| `--allowedTools RULE…` | See below. `--allowed-tools` too |
| `--disallowedTools NAME…` | Tools not offered to the model, whole ones only. `--disallowed-tools` too |
| `--mcp-config FILE` | `{"mcpServers": {"name": {"command", "args", "env"}}}`, stdio servers |
| `--max-turns N` | Model calls per prompt, 1,000 by default, including rejected calls and the turns that the end of a background command starts; summaries are not counted |
| `--timeout SECONDS` | The whole job; no limit without it |
| `--background-wait SECONDS` | How long a finished turn waits for background commands, 1800 by default |
| `-p`, `--print`, `--verbose`, `--strict-mcp-config`, `--input-format stream-json`, `--output-format stream-json` | Taken, and always so |
| `--help`, `--version` | On stderr |

## The key

It comes from a variable, from stdin or from Claude Switch's store, never as an argument. Wherever it
came from, commands and MCP servers start without every variable that holds it, without Claude Code's
and Anthropic's variables, every key variable a provider of oi-kit's list reads, and the ones Claude
Switch's settings name for its endpoints and search providers: the list a window's native tabs use.

A key of 8 characters or more is also cut out of every event, stderr and the session's file
(`[key removed]`), since an endpoint's error may repeat it. Text and the names in a call's input are
searched before they are written, so a line is always whole JSON; a number that happens to look like
the key is left. A key that is part of a word the events use themselves (`assistant`, say) could not
be kept out and is refused at the start.

On Linux the process is not readable by others of the same user (`PR_SET_DUMPABLE`). On Windows and
macOS a program of the same user can read another's starting environment, so `--api-key-stdin` is the
safest way there.

`--endpoint` reads Claude Switch's settings and credential store through `claude-switch-core`, with no
window code. An endpoint signed in with ChatGPT is refused: renewing its tokens replaces the saved
ones, which would sign the window out. So is a provider picked from the list in Settings: give its
address with `--base-url` instead. The saved key is read for the endpoint's own address, as a
window's tab reads it: one saved for another address, or before addresses were bound, is refused with
what to do, and nothing is sent. A subagent on another model of the endpoint runs in that model's
saved context window.

## Instructions and skills

Jobs use the same global and project instruction files, project memory and skill folders as native tabs.
Job instructions and `--append-system-prompt` follow the assembled session prompt.
Use `--no-instructions` to omit the instruction files and project memory, or `--no-settings`
to skip user settings, global instructions, project memory and user skills. With `--no-settings`,
give the endpoint directly with `--api-format` and `--base-url`.

## What may run

Nobody is there to answer, so a call that would ask is declined at once. The model reads why, and what
it may do instead. The decision is the crate's own (`approval.rs`, `rules.rs`), the same as in the
window: dangerous commands, commands that cannot be read, paths outside the folder, `.mcp.json`
and `.claude/` are never allowed by a rule.

| Mode | |
|---|---|
| `dontAsk` | Reading and searching only, plus what `--allowedTools` allows |
| `acceptEdits` | Also Write and Edit inside the folder |
| `auto` | Also commands, in the sandbox. An error at the start where there is no sandbox (Windows, for now) |

These modes are the program's own. The window's Open mode, which runs most calls unasked, does not
exist here.

Rules for `--allowedTools`, apart by spaces or commas:

| Rule | Allows |
|---|---|
| `Bash(cargo test:*)`, also `Bash(cargo test *)` and `Bash(cargo test*)` | Plain commands that start with these **words**, whatever follows them |
| `Edit`, `Edit(docs/**)` | Write and Edit in the folder, or of matching files in it |
| `WebFetch` | Fetching any page |
| `mcp__server`, `mcp__server__tool` | An MCP server's tools, or one of them |
| `Read`, `Grep`, `Glob`, `TodoWrite`, `BashOutput`, `KillShell`, `Task`, `Workflow`, `Skill`, `SessionHistory` | Nothing new: they always run |

There is **no way to allow every command** (decision E3): `Bash`, `Bash(*)` and programs that run
whatever they are given (`Bash(python:*)`, `Bash(bash -c:*)`) are errors. Mind that a rule allows
whatever follows: `Bash(git diff:*)` also allows `git diff --output=FILE`, which writes a file.

AskUserQuestion is not offered. WebSearch is not either, since it needs a search provider.

Skills and agent files come from the same folders as in the window (`NATIVE-AGENT.md`, "Skills" and
"Subagents"). A project's `.mcp.json` is never started.

A workflow (`NATIVE-WORKFLOWS.md`) runs within its call here, since nothing wakes a job: the call
answers when the run is over, with its result. Its agents' calls are allowed and declined as the
job's own are. `--disallowedTools Workflow` leaves the tool out.

## Events

Each line has `type`, `session_id` and a `uuid` of its own. stdout carries nothing else; words for
people go to stderr. What was cut, left out or could not be read of the instruction files is said
there when the job starts; the events are as they would be without it.

| Event | |
|---|---|
| `system` / `init` | First. `cwd`, `model`, `permissionMode`, `tools`, `mcp_servers`, `version` |
| `system` / `mcp_status` | The MCP servers started (at the first model call): each `connected` or `failed` with `error`, and `tools` |
| `assistant` | One whole block in `message.content`: `text`, `thinking` or `tool_use` |
| `user` | One `tool_result`: `tool_use_id`, `content` (text), `is_error` |
| `system` / `api_retry` | A model call failed and is tried again: `attempt`, `max_retries`, `error` |
| `system` / `warning` | Something to put right while the job goes on, in `message`: a context window that is not known and too small as assumed |
| `system` / `background_tasks_changed` | The background commands that run now, and that the job waits for: `tasks` of `task_id`, `task_type` (`local_bash`), `description` |
| `result` | A turn is over |

`result` has:

- `subtype`: `success`, `error_during_execution`, `error_max_turns` or `error_timeout`; `is_error`.
- `result`: the answer after the last tool call, or the error's text.
- `error_kind`, on errors: `auth`, `context_full`, `usage_limit`, `provider`, `turn_limit`,
  `time_limit`, `cancelled`, `input`, `start`, `session`, `stdout_closed` or `internal`.
- `num_turns` (ordinary model calls, failed ones too), `duration_ms` and `usage` of the turn, in Claude Code's fields.
  The two cache counts are left out when the endpoint did not report them, which is not the same as 0. Usage
  includes summary tokens and any counts the provider reports on rejected calls. Subagents' tokens are not counted, nor those of a workflow's agents.
  Use `--disallowedTools SessionHistory` to disable history access.
- `total_cost_usd` of the job so far, an estimate from the catalogue's prices; `null` when the model
  has none there.
- `permission_denials`: the declined calls, a subagent's with `parent_tool_use_id`.
- `user_message_uuids`: the messages that went into this turn.
- `unsent_user_messages`, only when there are any: how many messages were not sent because this turn failed or was
  stopped, its own when that was refused and those that waited behind it. `unsent_user_message_uuids` has the UUIDs
  of those that came with one, in their order.
- Reusing a UUID returns a separate error result with `is_error: true`, `error_kind: "duplicate_uuid"`,
  and the UUID in `rejected_user_message_uuid`. The error says whether that UUID was already recorded
  or is still waiting. A job whose only input is rejected exits with status 2. To retry, send a new UUID.

**There is one result per turn**, so a job with one prompt and no background command has one. The
last line is always a result, also for a wrong command line, whenever the program can still write. After a turn
that failed or met a limit nothing follows its result until the next prompt's turn begins. What there is to say of
MCP servers or in a warning after any result waits for the next turn too.

**Background commands:** a turn may end while a command it started still runs. The job then stays
open, also when stdin has closed. When the command ends the model is told and goes on, which gives
another result. That turn uses the calls left of the last prompt's `--max-turns`, so the job can end with
`error_max_turns` there. A command that still runs after `--background-wait` is ended.
After a turn that failed or met a limit the job does not go on by itself. With stdin closed it ends at once, with
that turn's exit code, and its commands end with it. With stdin open it waits for the next prompt, and the
model is told of the ended commands after that prompt's turn. As the job waits for none of them,
`background_tasks_changed` says before such a result that there are none; the next turn names those that still run.
A resumed job gives no command the ID of an earlier one, one that a subagent started and the model was told of
included. A summary of the conversation keeps what the model was told of a command, as background work. The
window's waking (`docs/NATIVE-AGENT.md`, "Background work") is off here: a command that reaches its
time limit is ended, and an MCP call is given up after 10 minutes.

## Exit codes

| | |
|---|---|
| 0 | The last turn succeeded |
| 1 | It failed: the model call, the key, or a conversation too long for the model |
| 2 | The job could not start, or stdin held something that is not a prompt |
| 3 | The session to resume is missing, in use, or belongs to another folder |
| 4 | The time limit or the turn limit |
| 5 | The endpoint's account is out of usage or credits, or kept answering 429 without a short `retry-after` |
| 6 | Nobody reads stdout any more, or its reader had not taken everything 10 seconds after the end |
| 130 | Cancelled: Ctrl+C, SIGTERM, SIGHUP, or the program that started the job has ended |

## Cancelling

SIGTERM or Ctrl+C (Ctrl+Break on Windows) stops the turn, ends what runs and writes the result; a
second one ends the program at once. Killing the process outright works too.

However the program ends, what it started ends with it: commands, background commands, subagents and
MCP servers. On Windows the process is in a Job Object that ends with it. On Linux and macOS a small
second process of the same program waits for the first one's end and then kills the process groups that
are left; it shows in the process list while a job runs. Without it no job and no command is started. A command that leaves its process group on
purpose (`setsid`) gets away on those two.

The job also ends when stdout has no reader any more, within a second, whether or not it has something
to write; and when the program that started it ends. A job started through a script that does not wait
for it ends with the script. Where the starting program cannot be watched (on Unix, when it was the
system's first process, as in a container), stderr says so.

Readers that stall do not hold the job up: the limits and a cancel still work, and notes for stderr are
dropped. At most 32 lines of stdin are taken in before the model has read them; more wait in the pipe.

## Sessions

Each session is a file of its own, `<id>.jsonl`, in the history format of the window:

| | |
|---|---|
| Windows | `%LOCALAPPDATA%\claude-switch-headless\sessions` |
| macOS | `~/Library/Application Support/claude-switch-headless/sessions` |
| Linux | `$XDG_STATE_HOME` or `~/.local/state`, then `claude-switch-headless/sessions` |

They do not show in Claude Switch's Sessions list. `--resume` works in the folder the session was
started in (its first line says which). The job exits with a session error if the same file is
open for writing in another job or window. The operating system holds the lock on `<id>.lock`
and releases it on close or crash. Filesystems without locking support use the history file
checks. A tool call cut off by a kill is not run again. Nothing is deleted by itself.

## Differences from Claude Code's stream-json

- Only the events and flags above. No partial messages, no control requests (interrupt,
  permissions), no hooks, no `rate_limit_event`.
- `--input-format` and `--output-format` are always `stream-json`; a prompt as an argument is an
  error.
- `auto` differs from a tab's Sandbox mode: web tools and every forced delete still need their own allowance,
  and on Linux and macOS `.git` and project settings in the working folder stay writable, hooks and config
  included, and sockets of services such as Docker's can be reached.
- `acceptEdits` covers Write and Edit only, no file commands. `auto` is Claude Switch's sandbox, not a
  model that judges calls.
- `Bash(cargo test)` without `:*` is an error, since rules compare first words. `--disallowedTools`
  takes no patterns.
- A failed model call gives `is_error` with `subtype` `error_during_execution`, the text in `result`
  and `error_kind`; Claude Code says `success` there for some.
- Own additions: `error_kind`, `unsent_user_messages`, `unsent_user_message_uuids`, `mcp_status`, `error_timeout`, the exit codes.
- A subagent's messages are not shown, only its Task call and answer, so files it edited are not in
  any event.
- `--mcp-config` takes a file, not JSON text, stdio servers only, and does not fill in `${VARIABLES}`.

## Known gaps

- Compaction uses the job's own model only; the handover writer of the window's settings is not here. A
  conversation that still outgrows the model ends with `context_full`.
- An answer with `x-should-retry: false` is not tried again.
- A 429 whose `retry-after` is up to a minute, such as a gateway that is busy, is waited
  for with growing waits, up to ten minutes for one model call; it then ends with `provider`, not
  `usage_limit`. Any other 429 is tried again three times, after its `retry-after` of up to an hour
  (oi-kit's rule). The `api_retry` event's `error` holds the `retry-after`. `--timeout` bounds both.
- A background command a subagent leaves running is not waited for; it ends with the job.

## What the bridge needs to use it

Read at claude-workers `06baf099ab399e1a63c995c3f25e04d10e1d62d2`. `tests/bridge.rs` checks every
field `bridge/src/runner/claude.rs` reads.

- Its event loop works as it is: session, texts, tool calls, edited files, retries, background
  commands, results and delivered messages. Closing stdin after the first result with nothing running
  is right.
- Its arguments need a branch: the endpoint and key flags, and other permission flags.
  `--permission-mode auto` fails on Windows; use `acceptEdits` with `Bash(...)` rules there.
  Read-only jobs must leave out `--disallowedTools` with patterns, `WebSearch`, and the
  `Bash(git diff*)` rules or accept their `--output`.
- `claude_env` removes every `CLAUDE*` variable, so the key's variable needs another name.
- Quota: read `error_kind` `usage_limit` (or exit code 5) from the result; there are no quota windows.
- Sessions: exit code 3 tells a session that cannot be resumed from a failed job.
