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

It also sends `model-gateway-usage: response` in the Chat Completions format, so that a Codex model's
answers are counted one by one. Where the gateway still gives zeros for an answer with tool calls and
the sum at the turn's end (Antigravity models), the tab shows the average of the turn's calls as the
context, or the last known size if that is more (never after an undo, which takes its turns out of
the conversation); its token breakdown is of one call too. A session reopened while a call waits for
an answer still averages that way, including calls before a steering message and calls saved with
all-zero usage by older versions.

The native tab labels catalogue prices as estimates. For summed usage, it prices the average
call. When the calls fell into different price tiers, the estimate can be high or low.

## Prompt caching

A provider caches a request from its start, so the start stays the same: the system prompt and the
tools are put together once per session and come out the same in every tab of a folder, and the
conversation is only added to. The date and the git branch change, so they are not in the system
prompt. They follow your message in a note that only the model reads, again only when they changed.
A compaction, an undo, another model, changed instruction files, skills, agents or MCP servers start
a new cache. Whether something is cached, from what size and for how long is the provider's decision.

`crates/agent/examples/cache_trial` measures it over an invented conversation of about 60,000
tokens per request: three new sessions of three requests each, one to a turn. It offers the read-only tools as
a tab does but runs none (a call is refused before anything happens, and the trial ends with it),
and allows at most nine requests, including retries. The 600,000 input-token budget uses reported
input plus estimates for attempts without a count. The first estimate uses one token per two measured
bytes. Later estimates use the last answer's input tokens per byte plus 15%. The byte count includes
the conversation and system prompt, with an allowance for tools and request fields. The default plan
is 540,000 tokens, with a 9,000-token margin for the next request at the planned size. The client
checks the budget before each attempt and follows no redirects. The endpoint supplies the actual token count after answering,
so an underestimate can exceed the budget. An answer without an input count stops the run. The key
is read from the variable you name.

```sh
cargo run --release -p claude-switch-agent --example cache_trial -- \
  --base-url http://gateway:8080 --model gemini-4-neon --key-env GATEWAY_KEY
```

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
