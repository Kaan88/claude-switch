# The native agent tab (experimental)

A native agent tab is a coding agent built into Claude Switch, in Rust, with no Node or Bun process
behind it. It talks to a model endpoint you add in Settings, such as your own gateway, and uses
the same chat pane as OpenCode tabs. It is meant to replace OpenCode's chat tabs for everyday work
at a fraction of their memory. OpenCode stays as it is, and stays the default, until native tabs
have proved themselves.

Open one from the ⋯ menu or the palette: **New native agent tab…**.

For jobs run by another program, see [the headless native agent](NATIVE-AGENT-HEADLESS.md). A
message returned after a save failure is ready to send again. If a tool result cannot be saved, the
turn stops and the result stays visible. A new turn, compaction, handover, model change, or close
retries the save first. If saving still fails, the tab stays open and explains why. After reopening
a session with a missing result, the model is told that the tool's outcome is unknown.

One window or headless job can write a native session at a time. Another window can read the
saved conversation. It shows who has the session when that information is available. Send
again after the first window closes to continue in the second. If the conversation or staged
undo changed, Switch reloads it and asks you to confirm again before sending, undoing,
redoing, summarizing, or changing models. Prompts return to the box for review. Held prompts
are saved with the tab and kept when its model changes. Restoring the same session from
two windows keeps their held prompts and preserves the second draft as a held prompt.
The operating system releases the
lock if the writer crashes. If Switch cannot open the lock, it opens the transcript for
reading and retries when you try to continue. Switch separates partial history lines from
new records with a line break, preserving the bytes already on disk.
On filesystems without locking support, Switch still checks for outside changes before
replacing history.

## Endpoints

Settings › Native agent lists the endpoints. Each one has:

- **Format:** Anthropic Messages (Claude models; keeps prompt caching), OpenAI Chat Completions
  (GPT models) or OpenAI Responses.
- **Address:** the endpoint's base URL; `/v1` is added.
- **API key:** kept in the system's credential store (Credential Manager, the Keychain, or a
  private file on Linux), never in the settings file. A variable name can stand in for it.
- **Models:** **Read models** asks the endpoint for its list, with the effort levels each one has.
  A context window can be set per model; empty uses oi-kit's catalogue.
- **Test** sends one short request.

**Sign in with ChatGPT** adds an endpoint that uses your ChatGPT Plus or Pro plan through
OpenAI's own sign-in in your browser, with no key (see `NATIVE-CHATGPT-SIGNIN.md`). The tokens
are kept in the credential store and renewed on their own. **Sign out** also ends the sign-in at
OpenAI.

## Tools

Read, Write, Edit, Bash, Grep, Glob, WebFetch, TodoWrite, AskUserQuestion, BashOutput and
KillShell, then WebSearch when a search provider is set, Task for subagents, Skill when there are
skills, and the tools of the tab's MCP servers.

- **Asking:** Write, Edit, Bash, WebFetch, WebSearch and every MCP tool ask before they run.
  **No** can carry a reason, which the model reads.
- **Always:** remembers a command's start, or a path pattern, for the folder or for every folder.
  A command that the safety checks call dangerous, or can't read, always asks. Settings ›
  Native agent lists the saved rules, each with Remove. The tab's menu also has
  **Allow edits in this folder without asking**, for Write and Edit only.
- **Background commands** show in the Shells panel (see "Background work").
- **Auto mode** runs commands in a sandbox on supported Linux and macOS systems.
  Commands can read almost all your files, including browser profiles, SSH files and
  Switch's own settings and sessions. They can write in the project and in the system's
  shared temporary folders (such as `/tmp`). If you allow network access, commands can send what they read and accept
  incoming connections. [Windows auto mode](NATIVE-WINDOWS-SANDBOX.md) is unavailable
  in this release.

## Background work

The agent need not wait for a long command, a long call of an MCP server or a worker's job. It goes
on, or ends its turn, and is told when the work ends.

- **Subagents** wait by default. Task returns a subagent ID. Pass it as `resume` in the same open session for another turn with the original model, tools and history. With `run_in_background` the answer comes as a notification, also when a slow call of the same step delays its saving. Permission questions still come to you. Stop ends these children too.
- **Commands:** started in the background, or moved there when they reach their time limit (2
  minutes unless the call says otherwise, 10 at most). A moved command is ended after 4 hours; one
  started in the background may be a server and has no limit.
- **MCP calls** move there after 2 minutes, and are ended after 12 hours.
- **Workers' jobs:** for each job that `run` starts, the tab waits in the background. The agent can
  list, message and cancel jobs meanwhile.

While a turn runs, the news goes in after the current step. When the tab is idle, it starts a turn,
and a small "Task notification" line in the chat says why. Endings close together make one message.
Text in the message box is not touched. You are notified at the end of that turn as of any other.

Stop or Undo during an automatic summary discards it. A handover you asked for goes on once its summary is written;
the new session then waits for you.

The tab can make up to 1,000 model calls after each message you write. This includes calls by
subagents, goal rounds, reviews, the title request and scheduled continuations. The count starts
over when your message enters the conversation, including while a turn is running. Taking a queued
message back leaves the count alone. The count survives a restart or model change. Subagents
leave the last 20 calls for the parent to finish and report. The limit notice lists the calls by use. A turn started by background news can use up to 40 of those calls. At the limit the goal
pauses and the tab waits for you.

Nothing starts by itself after **Stop**, after a failed turn (an error, a used-up limit, the limit of
model calls), while a question or permission waits for you, while an undo is staged, or in a tab just
opened. The news then comes with your next message, or once the question is answered or the undo
redone. Work the agent ended, or whose end it has read, is not told of.

Such a turn may do no more than any other: the same rules and questions apply. Output is passed on as
data, marked as not coming from you.

Each end reaches the model once. A telling counts only when it is in what the model reads: what a
compaction hides before the model answered, what an undo takes out, what could not be saved, is told
again. Stop holds back results from work running at that moment until your next message is saved.
Starting other work, resuming a goal or switching models does not release them. When you close the tab, pick another
model or write a handover, the tab saves the results first. If saving fails, the tab stays open so
you can retry.

Closing the tab or the app ends all of it, the workers' jobs too, since the tab runs their bridge.
When the conversation is opened again, the agent is told with your next message what ended that way. A
job's answer is kept under its ID (3 days by default), and the agent can ask for it again. A model
pick waits for background calls. Automatic compaction keeps the same session and running work.
When a handover is ready, a separate notice brings the new session the results the model never read.

### How it works

- `tools/shells.rs` is the session's ledger. Each start, change to a worker wait, cancellation and
  end is a native record in the session file, a subagent's background run included. The same writer
  and pending queue as for tool results save them in order. Reopening restores completed work even
  when its notice is still visible. A start with no end is reported as lost. The launching message
  distinguishes a pending tool response from an undone start, even when a provider reuses a call ID.
  Each stopped run records how many saved user submissions will release it. Automatic rounds do not
  advance that count, so a goal that is set or resumed after Stop goes on with new work while what
  Stop held back waits for the user's message.
- Output stays available by ID. Memory holds the first 16 KB and a rolling tail of about 1 MB.
  Results over 32 KiB keep a bounded prefix on disk and the end in the ledger, up to 200 MB
  together. The writer masks sensitive text in place and moves the file to `<session>.undo/work`.
  Missing bytes are reported. Opening the session for writing removes archives over seven days old.
- `news::delivery` caches its result per conversation version. It reads structured IDs, byte ranges and end status from notices and tool responses.
  The next request includes visible messages and the model has already seen messages it answered
  before compaction. A failed request is no answer. Undoing a read restores its range. Only the
  importer for older files needs the old response wording.
- `session.rs` decides when to send news. After a reply in the user's words it waits one step.
  A model change saves pending results and notices before opening the file again. Compaction
  appends a separate notice to the replacement conversation. Handover transfers unanswered
  results and their running waiters when the summary is applied. The summary does not
  lift Stop, even if held, restored and retried after a failed save, or sent later from the
  checkpoint saved before it left. Publication and switching
  share a lock so no ending can arrive between that last check and the switch.
- `session/autonomy.rs` admits automatic work (a goal's round, a review, a wake) and counts the
  tab's model calls at dispatch, shared with the subagents, the reviewer and the title request; the
  history records the count. Only one writer can hold a conversation file, and automatic work checks
  that the file still holds what the tab read and wrote: the file's end and time at once, and, when
  only the time moved, the whole file compared off the thread. `budget.rs` also keeps a turn that
  only news started to `Config::wake_turns` calls.
- The message has Claude Code's `<task-notification>` shape and `origin`, which Switch's transcript
  readers know. In a running turn it is wrapped in `<system-reminder>`, as a steered message is.
- Each call shares ownership of its server process. A handover reuses a running server when
  its configuration, working folder and environment exclusions match and its connection is
  alive: one whose process ended, or whose transport is over, is started anew, so a crashed
  server is not handed over again and again. Otherwise the old server
  stays alive for its outstanding calls and the new session starts its own. A connection that
  ends with a transport error, or that does not take a cancellation in time, is dead.
- A cancelled call has five seconds to end. A server that stopped reading keeps the cancel
  notice waiting on a full pipe; past the limit the call is let go of and the process ends with
  its last owner.
- Background work is the same call only over the same connection, which a shared server keeps:
  after a handover replaced the server under its name, the same call goes to the new one.
- A bridge `run` that takes longer than a call may hold the turn moves to the background like any
  call, and waits for its job once its answer names one. The model's own `result` call for a job the
  background waited for is answered from that wait, so the end is not told twice.
- `BashOutput` gives the next 28 KB of what was not read. A long notice previews the end and
  leaves the whole report available to read in order.
- Subagents are not woken (`Config::wake` is off): their Task call is over once they answer. A
  command of theirs ends at its time limit, as before.
- The rules and much of the wording follow OpenCode (MIT): `packages/core/src/tool/plugin/shell.ts`,
  `shell/result.ts` and PR #63699, read at `c3a0e3dea16b`. Its issue #55981 (a report beside the
  answer to a question confused the model) is why answers come first.

## Goals

Choose **Set goal…** in a native tab's menu. The tab starts work when idle. Each finished round gets a separate review. A missing result starts another round with what is missing. A blocker, a failed review, two rounds without progress or the round limit pauses the goal. The limit uses the goal setting in Settings › Chat (five by default, counting the first round).

Use **Pause**, **Edit goal…** or **Clear goal** above the toolbar or in the tab menu. Pause leaves the current turn to finish. Stop pauses the goal, ends the turn and all subagents, and cancels any planned continuation. A command can finish in the background. Its result waits for your next message. Undo removes the subagents started in the undone turns. Questions and permissions wait for your answer as usual. Switch keeps the goal text in the session's marks and reopens it paused. Setting or resuming a goal after Stop starts a fresh round count and uses the remaining model calls. Work that ran when you stopped still waits for a message of your own, also inside the goal's rounds; work the goal starts itself is told as usual. While a goal is active, the title request waits for it. At the call limit, **Resume with fresh budget** starts a new allowance. The estimated cost includes reviews at the reviewer's price.

**Settings › Native agent › Goal reviewer** defaults to the model, address and account the tab is using. A model change takes effect before the next round. Starting or resuming a goal uses the selected reviewer. It receives only the goal and bounded recent results as data in a separate request without tools.

## Usage limits

After a usage limit, **Try again** continues the interrupted task. When the provider gives a reset time and Switch can identify the account, **Continue at HH:MM** schedules one continuation at that local time. The notice uses the provider’s time zone when given and local time otherwise. It shows the local date for another day. Past or unknown reset times and waits longer than eight days leave only Try again. Nothing is scheduled until you choose it. **Cancel**, Stop, sending a message or changing models cancels it. A repeated limit needs a new choice. A paused goal stays paused.

The saved tab carries the choice across a restart. If the tab is more than 30 minutes late, it waits for you to choose **Try again**. Reopening a conversation separately does not schedule anything. Switch checks the session, last failed turn, folder, endpoint, model and sign-in or API key again. A changed credential invalidates the choice. Anonymous endpoints offer only **Try again**. For gateways, Switch can identify the gateway credential only. A gateway must keep that credential tied to the same upstream account.

Explicit reset fields in provider errors, timestamps and Claude's local reset notices are supported. An ordinary retry delay does not count as a reset time.

## In the tab

- `/model` and the model picker move the tab to another model or effort once its turn is over.
- `/sessions` lists the folder's native sessions. They also show in the Sessions list and Ctrl+K.
- `/undo` and `/redo` put back the files Write and Edit changed, from copies kept per turn.
  Changes made by Bash commands are not undone, and the tab says so.
- `/subagents N` sets how many subagents run at once, 4 by default. They use the tab's model,
  unless the call or an agent file names another.
- `/mcp` lists the tab's MCP servers, and `/mcp allow NAME` lets one of the folder's
  `.mcp.json` servers run.
- `/compact` writes a summary and goes on from it in the same session (below).
- Custom commands come from Claude Code's folders, `~/.claude/commands` and the project's
  `.claude/commands`; agents from `.claude/agents`; skills from `.claude/skills`. `$ARGUMENTS` and
  `$1` to `$9` work. Claude Code's `!` commands and `@` files stay plain text.

## MCP servers and the browser

Settings › Native agent has Switch's own list of MCP servers, which can copy OpenCode's once. A
project's `.mcp.json` server runs only after `/mcp allow`, and asks again if its command changes.

**Chrome and Firefox in native tabs** turns on OpenCode Browse, when it is installed. Reading a
page runs without asking; acting on one asks.

## Web search

Add a search provider in Settings › Native agent: SearXNG, Brave Search, Tavily or Exa. One is
used at a time. Brave, Tavily and Exa need a key, kept in the credential store. SearXNG needs its
address, and answers only once its `settings.yml` lists `json` under `search.formats`:

```yaml
search:
  formats:
    - html
    - json
```

## Long conversations

When the context passes the handover point in Settings › Handovers, the tab is compacted (hand over
automatically), asked (ask) or left alone (off). **Where it continues** there is for Claude tabs only:
a native tab's automatic summary is always a compaction in the same session, whatever it says. An
automatic compaction is quiet: no toast and no sentence in the chat, only the muted **Context
compacted** line with the summary folded away. The summary is written by the handover writer in
Settings (your OpenCode model, then Claude on your account, or the tab's own model when neither
can), and the model goes on from it. The earlier conversation stays on screen and in its file, the
message box keeps what you typed, and the point can trigger again later in the same session. A
message sent while the summary is written is kept: that summary is dropped without a word and
written again once the tab is idle. A failed automatic summary is reported and retried with growing
pauses. Reaching the handover point or getting a full-context error brings the next attempt forward.
Compaction waits for a staged undo to be resolved. If another window has continued the conversation,
the tab asks you to close and reopen it before writing a summary.
Late titles are safe. **Hand over to a new session** in the tab's
menu goes on in a new session in the same tab; `/compact` and the menu's **Compact** keep their
short feedback.

At the handover point a summary lands at once. On a tab whose history stays cached between turns
(Claude and Codex through the claude-workers gateway, or ChatGPT signed in), an automatic summary
may land earlier, from half the point, but only once the tab has been idle for its endpoint's
**Wait for a cold cache** (Settings › Native agent, under each endpoint beside its key). The wait
is each endpoint's own: a tab uses the wait of the endpoint it is on now, and one moved to another
endpoint by the model picker takes its token count and idle time along and waits that endpoint's
wait. Left on **Default**, it follows the endpoint's format: 55 minutes for Anthropic, 28 for
OpenAI-compatible and 30 for OpenAI Responses. These are estimates set just before the gateway
gives an idle conversation up (claude-workers 0.8.1: 59 minutes for Claude, 30 for Codex), so its
cache has usually gone by then; a summary can still cost a fresh write of the cache. Set the wait
to your gateway's idle time when yours differs. A change in Settings takes effect at once: a tab
that has already waited longer than the new wait is compacted right away. An edited model context
window takes effect after a short pause in typing. A Responses endpoint
with an API key (not ChatGPT) is not kept between turns and never lands early, so it has no wait
row. A single wait saved by an earlier Switch (`coldMinutes` under `nativeAgent`) is taken over by
every endpoint without a value of its own; the first save moves it into the endpoints in the file
and removes it.

If the endpoint is removed or its address or format changes, choose a model again in the tab or
restore the endpoint in Settings. Until then, the tab cannot use the endpoint's cold wait or send
a summary to its own model.

## Through claude-workers' gateway

Each native conversation sends a `model-gateway-session` header, so the gateway can keep one
Claude process, and its cache, per conversation. A summary or handover rewrites the history, so
it starts that process again.

## What is sent where

- Each turn goes to the tab's endpoint. Goal reviews go to the reviewer chosen in Settings.
- WebFetch fetches the address the model asks for, after you allow it.
- WebSearch sends the query to your search provider, after you allow it.
- Summaries for compaction and handovers go to the handover writer in Settings.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them.
- Undo copies: beside the conversation, per turn.
- Keys and sign-ins: the system's credential store.
