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
- **Background commands** show in the Shells panel. Agents combines subagents and worker jobs.
  Both panels put active entries first and sort by recency. New entries above the visible cards
  keep the reader's place.
- **Auto mode** runs commands in a sandbox on supported Linux and macOS systems.
  Commands can read almost all your files, including browser profiles, SSH files and
  Switch's own settings and sessions. They can write in the project and in the system's
  shared temporary folders (such as `/tmp`). If you allow network access, commands can send what they read and accept
  incoming connections. [Windows auto mode](NATIVE-WINDOWS-SANDBOX.md) is unavailable
  in this release.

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
  `$1` to `$9` work. Claude Code's `!` commands stay plain text.
- The native tab menu offers **New native tab in a worktree…**. Name the checkout or use the
  suggested name. Switch starts a new branch at this tab’s commit and uses the project’s worktree
  location, falling back to `.claude/worktrees`. The checkout shows in the existing worktree inventory.
  If it has submodules, the new tab shows the command to initialize them in that checkout.
- Right-click a sent prompt and choose **Fork from this prompt**. A new tab starts with the
  conversation before that prompt and puts the prompt in its message box. This also works across
  compaction. The new tab uses the same working folder and leaves project files as they are.
  The fork starts with its permission switches off and has its own live jobs.
- In the Files panel, open a diff and click a line. Shift-click extends the range. **Add comment**
  appends a quote with the file, line range, and comment to the draft. Repeat to collect more comments.
  If the diff changes while you write, select the lines again before adding the comment.
- `/btw QUESTION` opens a temporary answer card. It can run during a turn and has no tools.
  It uses the current model context, including any compaction summary, and sends a separate
  request with the tab's model settings and without the conversation's gateway session ID.
  The card shows its input and output tokens. The tab counts the call toward its cost, and its
  context meter still follows the main conversation. The card says when earlier turns were
  omitted or tool results shortened to fit. Changing the model keeps the card. Closing the tab
  cancels the request.
- Type `@` in the message box to find a file or folder in the tab’s working folder. Tab or Enter
  inserts its relative path when results are ready. The picker skips ignored paths, limits the scan,
  and leaves file reads to the usual Read tool.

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
  shape, so Switch's own session tools read them.
- Undo copies: beside the conversation, per turn.
- Keys and sign-ins: the system's credential store.
