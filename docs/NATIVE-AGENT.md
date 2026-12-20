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
- **Auto mode approval.** When a Bash command needs approval, you can allow it once, allow the
  exact command in the open session, save a rule if the existing safety checks allow it, or reject
  it. Approval keeps the command, folder, sandbox and network access shown when it asked. The
  headless agent declines calls that need approval. On Linux, a sandboxed command can change
  the permissions of files you own outside the project. Landlock still blocks writes to their
  contents.
- Git keeps its configured SSH command. Native Bash adds BatchMode to recognized OpenSSH commands inherited through GIT_SSH_COMMAND.
- **Auto mode** runs commands in a sandbox on supported Linux and macOS systems.
  Commands can read almost all your files, including browser profiles, SSH files and
  Switch's own settings and sessions. They can write in the project and in the system's
  shared temporary folders (such as `/tmp`). If you allow network access, commands can send what they read and accept
  incoming connections. [Windows auto mode](NATIVE-WINDOWS-SANDBOX.md) is unavailable
  in this release.
- **Background commands** show in the Shells panel (see "Background work").
- **Commands run unattended.** Input is closed, PowerShell is noninteractive, and common pager,
  editor, Git and SSH credential prompts are disabled. Pass required input as arguments or through
  an explicit pipe or redirection.
- **Long command output** shows the start and end, up to 50 KiB or 2,000 lines. Read can open the user-only
  temporary log for seven days. At 200 MB per command, the log keeps the first and latest output
  and reports dropped bytes. The 2 GB output folder evicts the oldest finished logs first.
  Saving stops if less than 5 GB of disk space would remain. The model still sees a bounded preview.
  Read, Grep and Glob can access a
  session's own command logs and its subagents' logs.
  Seven-day retention starts once each command finishes.
- **Undo** keeps a file if it was changed outside the tools between edits in the same turn.
- **Pictures and PDFs.** Read sends PNG, JPEG, GIF or WebP files up to 5 MiB to models with
  confirmed picture support. It extracts text from PDFs up to 16 MiB in a separate process
  with a 384 MiB memory limit and an eight-second deadline. Use `pages` with a page
  number or range such as `3-8`, up to 20 pages at a time.
  Switching to a known text-only model replaces old pictures with a marker in its requests.

## Background work

The agent need not wait for a long command, a long call of an MCP server or a worker's job. It goes
on, or ends its turn, and is told when the work ends.

- **Commands:** started in the background, or moved there when they reach their time limit (2
  minutes unless the call says otherwise, 10 at most). A moved command is ended after 4 hours; one
  started in the background may be a server and has no limit.
- **MCP calls** move there after 2 minutes, and are ended after 12 hours.
- **Workers' jobs:** for each job that `run` starts, the tab waits in the background. The agent can
  list, message and cancel jobs meanwhile.

While a turn runs, the news goes in after the current step. When the tab is idle, it starts a turn,
and a small "Task notification" line in the chat says why. Endings close together make one message.
Text in the message box is not touched. You are notified at the end of that turn as of any other.

The news is not your message, so it does not start a turn's budget of model calls over: the budget
counts from the last message you wrote. A turn that only news starts may make 40 model calls of its
own. You are told when a turn stops at either limit, and nothing starts by itself after that.

Nothing starts by itself after **Stop**, after a failed turn (an error, a used-up limit, the limit of
model calls), while a question or permission waits for you, while an undo is staged, or in a tab just
opened. The news then comes with your next message, or once the question is answered or the undo
redone. Work the agent ended, or whose end it has read, is not told of.
Permission prompts and turn endings are published after the session changes state. An answer or
new prompt can act on that state as soon as the pane receives the event.

Such a turn may do no more than any other: the same rules and questions apply. Output is passed on as
data, marked as not coming from you.

Each end reaches the model once. A telling counts only when it is in what the model reads: what a
compaction hides before the model answered, what an undo takes out, what could not be saved, is told
again. When you close the tab, pick another model or write a handover, news that was not told of yet
is saved first, as your next message would have brought it.

Closing the tab or the app ends all of it, the workers' jobs too, since the tab runs their bridge.
When the conversation is opened again, the agent is told with your next message what ended that way. A
job's answer is kept under its ID (3 days by default), and the agent can ask for it again. A model
pick waits for background calls, and an automatic handover to a new session waits for all background
work while the conversation still fits. A handover's summary carries the ends of background work the
model never read.

### How it works

- `tools/shells.rs` keeps all background work in one list: what runs, its output and how it ended.
  The output kept is the first 16 KB and the newest MB, so a command that writes without end costs no
  more memory than one that writes little. Once an undo made final takes the call that started work
  out of the conversation, its output is let go of.
  `news.rs` makes the message from what ended and was not told. Nothing of it is in the queue of the
  user's messages, so Stop cannot give it back as unsent text.
- Whether the model was told of an end is not kept as a flag: `news::scan` reads it from the
  conversation wherever it matters. A telling counts when it is in the part of the conversation the
  model reads, or when a model answer followed it before a compaction. So a notice whose request
  failed is told again once compaction hides it, a notice an undo took out is told again, and what
  the model read itself (`BashOutput` that says the command ended, `KillShell` on what ended, the
  bridge's `result` or `cancel`) counts as told only as the answer says.
- `session.rs` decides when: `Steer` between two steps, the end of a turn, or `wake_soon` at rest.
  After an answer in the user's words the news waits one step, so it never stands beside the answer.
  `Session::settle` saves untold news without a turn, as the next message would have brought it:
  the window calls it before a model pick or a handover summary, and a session does it when it ends.
- `budget.rs` counts the model calls of a turn from the last message the user wrote (after oi-kit's
  `max_turns`, Apache-2.0); a notice is not the user's message. `Config::wake_turns` is what a turn
  that only a notice started may do.
- The message has Claude Code's `<task-notification>` shape and `origin`, which Switch's transcript
  readers know. In a running turn it is wrapped in `<system-reminder>`, as a steered message is.
- When a session opens, its conversation is read (`news::scan`) for work whose end is not told of. A
  job the model cancelled itself is not lost.
- A bridge `run` that takes longer than a call may hold the turn moves to the background like any
  call, and waits for its job once its answer names one. The model's own `result` call for a job the
  background waited for is answered from that wait, so the end is not told twice.
- `BashOutput` on work that ended gives the next 28 KB of what was not read, so a long report is read
  whole; on work that runs it gives all that is new, cut in the middle.
- Subagents are not woken (`Config::wake` is off): their Task call is over once they answer. A
  command of theirs ends at its time limit, as before.
- The rules and much of the wording follow OpenCode (MIT): `packages/core/src/tool/plugin/shell.ts`,
  `shell/result.ts` and PR #63699, read at `c3a0e3dea16b`. Its issue #55981 (a report beside the
  answer to a question confused the model) is why answers come first.

## In the tab

- `/model` and the model picker move the tab to another model or effort once its turn is over.
- `/sessions` lists the folder's native sessions. They also show in the Sessions list and Ctrl+K.
- `/undo` and `/redo` put back the files Write and Edit changed, from copies kept per turn.
  This includes Write and Edit calls made by a subagent in that turn. Bash changes are outside undo.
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
If a server disconnects, its next tool call gets one connection attempt with a 30-second limit.
A call interrupted by the disconnect is never replayed. The original tool list stays fixed for
the session.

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

When the context passes the handover point in Settings › Handovers, the tab offers or starts a
handover or a compaction, as those settings say. **Compact** keeps the same session: the summary
is written by the handover writer in Settings (your OpenCode model, then Claude on your account,
or the tab's own model when neither can), and the model goes on from it. The earlier conversation
stays on screen and in its file. **Hand over** goes on in a new session in the same tab.

At the handover point a summary lands at once. On a tab whose history stays cached between turns
(Claude through a gateway that keeps the session, or ChatGPT signed in), an automatic summary may
land earlier, from half the point, but only after the tab has been idle for **Wait for a cold
cache** in Settings › Native agent (30 minutes by default). By then the cache has gone cold
anyway, so the summary costs nothing extra. Set the wait to your gateway's idle time.

## Through claude-workers' gateway

Each native conversation sends a `model-gateway-session` header, so the gateway can keep one
Claude process, and its cache, per conversation. A summary or handover rewrites the history, so
it starts that process again.

## What is sent where

- Each turn goes to the tab's endpoint.
- WebFetch fetches the address the model asks for, after you allow it.
- WebSearch sends the query to your search provider, after you allow it.
- Summaries for compaction and handovers go to the handover writer in Settings.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them. Only one session can write each file.
- Undo copies: beside the conversation, per turn.
- Keys and sign-ins: the system's credential store.
