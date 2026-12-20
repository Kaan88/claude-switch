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
- **Background commands** show in the Shells panel.
- **Auto mode** runs commands in a sandbox on supported Linux and macOS systems.
  Commands can read almost all your files, including browser profiles, SSH files and
  Switch's own settings and sessions. They can write in the project and in the system's
  shared temporary folders (such as `/tmp`). If you allow network access, commands can send what they read and accept
  incoming connections. [Windows auto mode](NATIVE-WINDOWS-SANDBOX.md) is unavailable
  in this release.

## In the tab

- `/model` and the model picker move the tab to another model or effort once its turn is over.
  A model picked while the tab opens is applied when the session is ready, including after
  **Try again**. The choice takes effect before a new tab sends its handover. A message already
  staged for sending finishes saving and sending before the model changes.
  Approvals and questions from a reopened session appear first so you can answer them.
- `/sessions` lists the folder's native sessions. They also show in the Sessions list and Ctrl+K.
- `/undo` and `/redo` put back the files Write and Edit changed, from copies kept per turn.
  Changes made by Bash commands are not undone, and the tab says so.
- `/subagents N` sets how many subagents run at once, 4 by default. They use the tab's model,
  unless the call or an agent file names another.
- `/mcp` lists the tab's MCP servers, and `/mcp allow NAME` lets one of the folder's
  `.mcp.json` servers run.
- `/compact` writes a summary and goes on from it in the same session (below).
- Custom commands come from Claude Code's folders, `~/.claude/commands` and the project's
  `.claude/commands`; agents from `.claude/agents`. `$ARGUMENTS` and
  `$1` to `$9` work. Claude Code's `!` commands and `@` files stay plain text.

## Instructions

A native tab reads your instructions in the background when it opens and sends them with every
request. Model and effort changes and `/mcp allow` keep the instructions the tab started with.
The global file and the project's files are each read within three seconds. A part that takes
longer is left out and the tab says so; the other part is kept, and a path that did not answer in
time is not asked again while the tab opens. A tab whose session could not be opened says what
went wrong, with **Try again**.

- **Global instructions**, your rules for every project. Settings › Native agent says which file is
  in use. Switch's own is `AGENTS.md` in its settings folder (`%APPDATA%\claude-switch` on Windows,
  `~/.config/claude-switch` on Linux, `~/Library/Application Support/claude-switch` on macOS). While
  it does not exist, `~/.claude/CLAUDE.md` is used. **Copy** makes it from Claude's file, **Create**
  makes an empty one; from then on Claude's is no longer read. You can also choose another file, or
  none. At most 32 KiB of it is sent, whatever the project's files take.
- **Project instructions:** the `AGENTS.md` (or, where there is none, `CLAUDE.md`) of the tab's
  folder and of each folder above it, nearest first, 64 KiB in all. They win over the global ones.

A file that is both is sent once. Subagents get the same instructions. The tab says when a file was
cut, missing, unreadable or left out, and again when a file that was read well at one opening is
cut, left out, missing or unreadable at a later one. It also says when one is over 16 KiB, once per
file and session, and the agent is told to suggest shortening it, never to cut it unasked.

A project's file is read where it really is. One that is a link to a file outside the project, or
to a private file such as a key file in Switch's settings folder, is not sent, and the tab says so.
The files chosen in Settings may be links; one that leads to a private file is not read either.
The session uses these checks for agent files and custom commands too, including command refreshes.
Instruction notices and the full `/mcp` list appear in the scrollable chat, where they came in the
conversation: new messages come after them.

## Skills

A skill is a folder with a `SKILL.md`. Native tabs read them from four places; on equal names the
first wins:

1. the project's `.agents/skills`, the folder Codex and OpenCode read too
2. the project's `.claude/skills`
3. `skills` in Switch's settings folder (Settings › Native agent, **Open**)
4. `~/.claude/skills`

None of them has to exist. A skill of the project may not lead out of the project (a link), and
no skill is a private file: such a skill is not listed, and the Skill tool gives an error when a
listed skill's file was changed into one. A command that names Switch's settings folder always
asks, so running a script that comes with a skill kept there asks each time.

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

- Each turn goes to the tab's endpoint.
- WebFetch fetches the address the model asks for, after you allow it.
- WebSearch sends the query to your search provider, after you allow it.
- Summaries for compaction and handovers go to the handover writer in Settings.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them.
- Undo copies: beside the conversation, per turn.
- Your global instructions and skills: `AGENTS.md` and `skills` in the settings folder.
- Keys and sign-ins: the system's credential store.
