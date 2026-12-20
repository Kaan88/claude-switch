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
again after the first window closes to continue in the second. The operating system releases
the lock if the writer crashes. On filesystems without locking support, Switch still checks
for outside changes before replacing history and leaves partial lines in place.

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

**SessionHistory** searches earlier messages for words or reads a numbered range. It returns
up to 12,000 characters at a time, with an offset for the next page. It only sees this conversation
and subagents registered in this session by their Task call ID. It takes no file path and never
asks for permission. Search and read return only model-visible text with the endpoint key redacted. Undo removes access to discarded subagents. Retrieved text is untrusted data.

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

While working, the agent can compact between model calls and continue the same request.
It waits for all tools, permissions and subagents in the step. It reserves at least a fifth of
the window for answers and tool results (64K on a 272K model). A rejected context gets one
retry after compaction. If two attempts to write the summary fail, work stops with the session
saved. Automatic handovers use the configured writer. Otherwise mid-turn summaries stay on
the tab's own endpoint, as they do in headless jobs.

Switch verifies the address, wire format, model and key or live sign-in before using the tab's
own model to summarize. It reuses the last request's instructions, tools and messages, appends
any exchange completed since that request, then asks for a checkpoint. The Findings section
carries exact numbers, names, paths, decisions and errors forward, including from the previous
checkpoint. Switch carries Findings forward with the conversation, including after a model or
account change. Outside writers receive their usual filtered input. Switch adds earlier findings
to their checkpoint locally.

If the full request exceeds the window, Switch splits the projected conversation into parts. This
uses the latest checkpoint, its retained tail, and the exchanges after it. Reopened tabs without
a live request use the same projection. If a part still has no useful fields after one retry,
the compaction stops. Findings get one quarter of the model's input allowance. Older lines give
way first, and SessionHistory can still find them in saved checkpoints. If the checkpoint body
exceeds its budget, the tab's model gets one request to shorten it. Switch uses a 64,000-token
window when the size is unknown.
An outside writer receives only assistant text, focus and tool categories. Earlier summary
markers and the local call list stay with the session.

When a compaction summary has no useful fields, Switch asks once more for concrete findings.
If it still gets no facts, the muted line says “Thin summary” and work continues with local history.
The local list gives one identifying argument per earlier call, such as a file path, up to
200 command characters, query, URL or the first MCP argument. Repeated reads of the same file
are grouped by outcome. The oldest entries give way first.

The model also keeps up to a quarter of the running point in recent
tokens (at most 15,000), including whole tool exchanges. Large results are shortened individually in the model's
copy. Earlier instructions, answers, rejection reasons and call outcomes are drawn from the
original history. If a message is too long, the summary gives its SessionHistory range. Pictures
count as about 1,600 tokens each, including screenshots inside tool results. The model sees
a new screenshot even when the surrounding text needs shortening. This includes embedded MCP images.
The summary reader skips picture data in oversized native records. Each subagent uses the window
of its selected model when known.

Undo and redo work across summaries, including those saved by older versions. Committing
an undo appends a small `cut` record naming the first prompt removed. Older versions ignore
this record and can show or send the undone turns if you reopen that session there. Switch
can still read older sessions with large replacement records.

A turn allows 1,000 ordinary model calls by default, including rejected calls. Summary requests are separate.
When usage is zero, Switch estimates the projected messages, instructions and tool definitions.
Two consecutive summaries that leave more than three quarters of the point in use stop further
automatic work with an explanation. A completed final answer is shown and saved.
Background preparation leaves the last call for
the turn. Stop cancels it and clears any compaction waiting for the end of this turn.
The context panel includes reported outside writer tokens and costs in the totals. It shows
**not counted** when a writer gives no counts. Summary requests do not fill the tab's window.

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
Compaction and handover wait for a staged undo to be resolved. If another window has continued the conversation,
the tab asks you to close and reopen it before writing a summary.
Late titles are safe. **Hand over to a new session** in the tab's
menu goes on in a new session in the same tab; `/compact` and the menu's **Compact** keep their
short feedback.

Before automatically sending a native handover, Switch checks the destination against the new
session's address, format, model and credentials. If the destination changed, the handover stays
in the outgoing list for review and manual sending. The message box keeps the user's text and
pictures in the new session. Reopening restores the draft and holds any saved unsent handover.

For long conversations with automatic handovers, an outside writer starts on finished parts in
the background. The session's `.parts` file holds those summaries and intermediate merges.
A growing final part waits for compaction. Short conversations make no background requests.
Changes to evidence or instructions invalidate the affected parts. Switch checks the writer and
consent before sending each part. The tab's own model writes its checkpoint when compaction starts.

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
Claude process, and its cache, per conversation. A summary or handover changes the history sent to the model, so
it starts that process again.

## What is sent where

- Each turn goes to the tab's endpoint.
- WebFetch fetches the address the model asks for, after you allow it.
- WebSearch sends the query to your search provider, after you allow it.
- The handover writer in Settings receives assistant text, focus and tool categories. Only the
  session’s own model can also receive user text, arguments and results when it writes summaries.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them.
- Undo copies: beside the conversation, per turn.
- Keys and sign-ins: the system's credential store.
