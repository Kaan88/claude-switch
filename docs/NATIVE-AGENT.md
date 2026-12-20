# The native agent tab (experimental)

A native agent tab is a coding agent built into Claude Switch, in Rust, with no Node or Bun process
behind it. It talks to a model endpoint you add in Settings, such as your own gateway, and uses
the same chat pane as OpenCode tabs. It is meant to replace OpenCode's chat tabs for everyday work
at a fraction of their memory. OpenCode stays as it is, and stays the default, until native tabs
have proved themselves.

Open one from the ⋯ menu or the palette: **New native agent tab…**.

## Endpoints

Settings › Native agent lists the endpoints. Each one has:

- **Format:** Anthropic Messages (Claude models; keeps prompt caching), OpenAI Chat Completions
  (GPT models) or OpenAI Responses.
- **Address:** the endpoint's base URL; `/v1` is added.
- **API key:** kept in the system's credential store (Credential Manager, the Keychain, or a
  private file on Linux). Switch binds the saved key to the scheme, host, and port shown when it
  is saved. If any of those change, enter the key again. The first start binds legacy keys to the addresses the old version already used them with,
  because Switch cannot tell which addresses the keys were originally entered for. A variable name can stand in for a saved key.
- **Models:** **Read models** asks the endpoint for its list, with the effort levels each one has.
  A context window can be set per model; empty uses oi-kit's catalogue.
- **Test** sends one short request.

**Sign in with ChatGPT** adds an endpoint that uses your ChatGPT Plus or Pro plan through
OpenAI's own sign-in in your browser, with no key (see `NATIVE-CHATGPT-SIGNIN.md`). The tokens
are kept in the credential store and renewed on their own. **Sign out** also ends the sign-in at
OpenAI.

## Providers

**Add a provider** in Settings › Native agent is one list to search: **Custom endpoint** (an address
of your own, as above), **ChatGPT plan**, then every model provider that oi-kit, the library under
the native agent, brings: about 60. Picking one asks only for what it needs:

| Provider | What it asks for |
|---|---|
| Most (DeepSeek, Groq, Mistral, Moonshot, Z.AI, Fireworks, Together, NVIDIA, OpenCode Zen, OpenRouter, Google Gemini, OpenAI, Anthropic, …) | An API key, with a link to the page that gives one |
| Servers of your own (Ollama, LM Studio, llama-swap, Lemonade, …) | Their address, filled in for this computer. No key; one can be saved if your server asks for it |
| Azure AI Foundry | The endpoint (a project, a resource or one serverless deployment), the deployments' names and a key |
| Databricks, Databricks AI Gateway | The workspace URL and a token |
| Snowflake Cortex | The account and a token |
| amazee.ai, VMware Tanzu | Your endpoint's address and a key |

The address, the format and the headers come from oi-kit and are shown, so you see where your key
goes before you type it. Some entries carry headers oi-kit's makers agreed with the provider (such as
`x-title: goose`); they are shown too.

- **Keys** are API keys and tokens only. Provider requests can follow redirects within the same
  origin. Requests refuse a redirect that changes the scheme, host, or port. Reading the model list
  on a custom endpoint requires a direct response. If a preset update changes its origin, remove
  the endpoint and add it again.
- **Remove** beside the saved key deletes it from the credential store. If the app closes before
  deletion finishes, the next start retries it. Removing an endpoint also removes its saved key.
  A tab that already opened with a removed key can keep using its current client until it closes.
  Saving a replacement key refreshes that endpoint's open tabs before their next request.
  If the first key save is interrupted, the provider stays in Settings and asks for the key again
  if the credential store did not receive it.
- **Pictures** wait up to two seconds for the selected model's capabilities to load. If picture
  support is still unknown after lookup, custom endpoints can receive the picture and presets keep
  it unsent. A model known to take only text keeps the message and its pictures unsent.
- **Models** are the provider's own list where it has one (its text models that can use tools, 64 at
  most), else oi-kit's. **Models by name** adds any other, and they stay when the list is read again.
  **Read models** refreshes discovered context windows, including the windows of Azure and Databricks
  deployment aliases and exact OpenRouter variants. Switch checks models added by name first and
  keeps a previously read window if it gets only a fallback. A window you type takes precedence. Clear it
  and read the models again to use a discovered value. Older saved limits with no source recorded
  are treated as manual limits.
- **Ollama** runs a model with a window of its own choosing, often a small one. Type a context window
  for the model, and Switch asks Ollama for that.
- **Effort** levels are offered for the models that take them. oi-kit has one level above high, so
  **max** and **xhigh** are the same there.
- **Snowflake** gives its answer whole rather than in pieces, takes no pictures and reports no token
  counts, so the context panel stays empty.

**Not tried yet:** every provider in this list was tested against a scripted server in Switch's own
tests, never against the real service. That includes OpenAI's and Anthropic's own APIs with a key.
Addresses, formats and model names are oi-kit's; if one fails, **Test** shows what the provider
answered.

Left out of oi-kit's list: live voice, which is not a chat, and models run inside Switch itself
(`local_inference`), which would add a large native build. Use Ollama or LM Studio for local models.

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
- **CLI sign-in:** Commands run without provider key variables. If a CLI uses one of those variables
  to sign in, set up that CLI's own sign-in or credential mechanism before using it from a native tab.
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
(Claude and Codex through the claude-workers gateway, ChatGPT signed in, or providers using
Anthropic cache markers), an automatic summary may land earlier, from half the point, once the tab has been idle for its endpoint's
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
every gateway endpoint without a value of its own; the first save moves it into the endpoints in the file
and removes it.

If the endpoint is removed or its address or format changes, choose a model again in the tab or
restore the endpoint in Settings. Until then, the tab cannot use the endpoint's cold wait or send
a summary to its own model.

## Through claude-workers' gateway

Each native conversation sends a `model-gateway-session` header, so the gateway can keep one
Claude process, and its cache, per conversation. A summary or handover rewrites the history, so
it starts that process again.

## What is sent where

- Each turn goes to the tab's endpoint. The header for claude-workers' gateway goes only to your own
  endpoints, never to a provider of the list.
- Picture attachments use image parts. A path in message text stays text. Models known to take
  only text get an image omission marker in replayed history.
- WebFetch fetches the address the model asks for, after you allow it.
- WebSearch sends the query to your search provider, after you allow it.
- Summaries for compaction and handovers go to the handover writer in Settings.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them.
- Undo copies: beside the conversation, per turn.
- Keys and sign-ins: the system's credential store.
