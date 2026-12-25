# The native agent tab (experimental)

A native agent tab is a coding agent built into Claude Switch, in Rust, with no Node or Bun process
behind it. It talks to a model endpoint you add in Settings, such as your own gateway, and uses
a chat pane of its own beside Claude's tabs. It replaced the OpenCode tabs of earlier versions
([what became of them](OPENCODE-CHAT.md)).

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
and queued prompts are saved with the tab until written to the session history. On reopening,
Switch silently skips prompts already recorded, even if their turns failed. The others are held
for review and wait for you to send them. Each submission has its own ID, so identical text in
two prompts is safe. Restoring the same session from two windows keeps their held prompts and
preserves the second draft as a held prompt. A handover carries pending work to the new tab for review.
The operating system releases the
lock if the writer crashes. If Switch cannot open the lock, it opens the transcript for
reading and retries when you try to continue. Switch separates partial history lines from
new records with a line break, preserving the bytes already on disk.
On filesystems without locking support, Switch still checks for outside changes before
replacing history.

## Endpoints

Settings › Native tabs › Models lists the endpoints. Each one has:

- **Format:** Anthropic Messages (Claude models; keeps prompt caching), OpenAI Chat Completions
  (GPT models) or OpenAI Responses.
- **Address:** the endpoint's base URL; `/v1` is added.
- **API key:** kept in the system's credential store (Credential Manager, the Keychain, or a
  private file on Linux). Switch binds the saved key to the scheme, host, and port shown when it
  is saved. If any of those change, enter the key again. The first start binds legacy keys to the addresses the old version already used them with,
  because Switch cannot tell which addresses the keys were originally entered for. A variable name can stand in for a saved key.
- **Models:** **Read models** asks the endpoint for its list, with the effort levels each one has.
  Set a context window per model or clear it to ask the endpoint again.
- **Test** sends one short request.

**Sign in with ChatGPT** adds an endpoint that uses your ChatGPT Plus or Pro plan through
OpenAI's own sign-in in your browser, with no key (see `NATIVE-CHATGPT-SIGNIN.md`). The tokens
are kept in the credential store and renewed on their own. **Sign out** also ends the sign-in at
OpenAI.

Where the sign-in's model list names faster versions of a model, the picker, `/model` and Task offer
them after it, such as `gpt-6.2-sol-fast`, with the list's own words on speed and usage. The request
names the real model and the list's tier. Switch never picks one itself, and its own requests (titles,
summaries, reviews) stay at the usual speed; a `/btw` question runs at the chat's. Subagents and workflow
agents of a fast chat run at normal speed unless the Task call, an agent file or a workflow step names a
version, which the model is told to do only when you or an agent file asks. A resumed subagent keeps its
version, or is refused if the list dropped it. `/model`
takes the full name; a part of a name that also fits the model means the model. If the list stops naming
the version you chose, nothing is sent until you choose another. OpenAI's real list names the versions;
a request at that speed has not been tried with a real account (see "Fast and Ultrafast" in `NATIVE-CHATGPT-SIGNIN.md`).

Signed-in requests send a stable cache ID and place the system prompt first. The endpoint's
routing token stays in memory for one turn. If the endpoint refuses the routing additions,
Switch retries without them. A refusal of the developer role triggers a retry with `instructions`.

API-key Responses sessions use the endpoint address and sign-in method to identify saved
reasoning. If the endpoint rejects that reasoning after a key change, Switch retries once and
sends the rest of the conversation without the encrypted reasoning for that session. Headless resumes also check the saved endpoint name.

The manual sign-in check reports cached tokens over tool steps, a later turn and a reopened
session with an approximately 14,000-token prompt. See `NATIVE-CHATGPT-SIGNIN.md`.

## Providers

**Add a provider** in Settings › Native tabs › Models is one list to search: **Custom endpoint** (an address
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
- **In a tab** the key is read for the endpoint the tab opened on, again for each request that
  needs one: its turns, a side question, a subagent, a title and a summary. Moved to another
  endpoint, a tab reads that one's key from then on. An endpoint replaced or moved in Settings
  leaves its open tabs as they were: nothing is sent, and the tab says its endpoint changed. A
  fork is not opened on an endpoint replaced while its conversation was copied. Every key a
  session used is kept out of its file, a replaced one together with the one before it.
- **Pictures** wait up to two seconds for the selected model's capabilities to load. If picture
  support is still unknown after lookup, custom endpoints can receive the picture and presets keep
  it unsent. A model known to take only text keeps the message and its pictures unsent.
- **Models** are the provider's own list where it has one (its text models that can use tools, 64 at
  most), else oi-kit's. **Models by name** adds any other, and they stay when the list is read again.
  **Read models** refreshes discovered context windows, including the windows of Azure and Databricks
  deployment aliases and exact OpenRouter variants. Switch checks models added by name first and
  keeps a previously read window if it gets only a fallback.
- **Gateway models.** The native model picker shows **Claude**, **Codex**, or **Antigravity**
  beside each route that the gateway identifies. Its floating Claude aliases (`default`, `opus`,
  `sonnet`, `haiku`, `fable`) are hidden unless already selected in the tab. Saved choices still
  work. `/model haiku` skips a hidden alias; `/model <endpoint>/haiku` still picks it. Other endpoints keep their names and lists. Older model lists still show without backend
  labels; use **Settings › Native tabs › Models › Read models** on that endpoint to refresh them.
- **Context windows.** Settings shows the size in use. A size you type takes precedence. Switch
  remembers the last size the endpoint reported for that exact name even while you have an override.
  Clearing a typed size restores that report. Clearing a reported size lets Switch use the catalogue
  until the endpoint reports again. Either action checks the endpoint in the background. A new
  report can be smaller. Editing a different size does not cancel the check.
  Without a report, Switch uses the larger of the last cleared size and the catalogue size.
  Clearing a corrected entry replaces the earlier bound. Clearing an empty field keeps it. If the catalogue
  has no size for an effort name such as `claude-opus-5-5-high`, Switch looks up its base model at
  this endpoint each time. An override on the base therefore lasts only until you clear it.
  OpenRouter variants without a known size can also use a report for the base name, even when
  the base is absent from the picker.
  A lower limit learned from a refusal still caps the result until you reset or override it.
  A model with no known size still shows a warning.
- **Model list changes.** Chats and subagents use the same rules after restart or after a model
  disappears and returns through **Read models** or **Models by name**. Accounts sharing an
  address can list different models. Changing the address starts a separate history. Automatic
  reads keep the saved list on a fallback or empty reply. After changing the address for a key from
  a variable, use **Read models** or **Test** to verify it before automatic checks can resume.
  Switch preserves older settings with no source flag as manual sizes. Older automatic sizes have
  no record of how they were obtained, so Switch keeps them as the last report until updated or cleared.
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

Read, Write, Edit, Bash, Grep, Glob, WebFetch, TodoWrite, AskUserQuestion, BashOutput, KillShell and
SessionHistory, then WebSearch when a search provider is set, WebResearch with a Brave key, Task for subagents, Workflow for
workflows (below), Skill when there are skills, and the tools of the tab's MCP servers.

- **Permission mode**, one per tab, in the tab's `⋯` menu, on the message box's **Mode** button and
  with `/permissions ask|edits|open|sandbox`. A change holds at once, for the running
  turn and its subagents too: waiting cards that the new mode allows settle themselves, and calls
  that have not started ask again if it no longer does. Worktree tabs and forks start in their
  tab's mode.
  - **Open** (the default): everything runs without asking, in any folder and without a sandbox.
    That includes deletes, force pushes, `.git` and other protected files, WebFetch, WebSearch, WebResearch and
    MCP tools. Only the file tools still ask: Read, Grep, Write and Edit for `.env` files (not the
    `.example`, `.sample` and `.template` ones), and these with Glob for credential and private folders. In every mode, no file tool touches
    Switch's own settings folder, which holds its keys; only its AGENTS.md and skills are open to
    reading and to edits you approve. Commands are not checked for any of this.
  - **Ask**: Write, Edit, Bash, WebFetch, WebSearch, WebResearch and every MCP tool ask before they run, unless
    a saved rule covers the call. Reading runs, except for the `.env` files and private folders
    named under Open.
  - **Edits**: as Ask, but Write and Edit run without asking inside the tab's folder, `.env` files
    there included. Protected project files (`.git`, `.claude`, `.mcp.json`, `.vscode`, `.cargo` and
    the like) still ask.
  - **Sandbox**: auto mode, below, with network access as its option. Commands run in a sandbox
    without asking. Write and Edit run as in Edits, also in the temporary folders. The extra
    folders of Settings are for commands only. Full network access also allows WebFetch,
    WebSearch and WebResearch. A command’s site list alone grants none of these tools.
    Otherwise the web tools and MCP tools use their own permissions as in Ask.

  Native tabs saved before there were modes move to Open, which the window says until you close
  the message. A mode you pick is kept with the conversation: opened again from the list, copied or
  handed over to a new native session, it stays. A call that waited when Switch closed waits again, in Open too, until you
  answer it, or change the mode or a rule in that tab so that it is allowed. Moving a tab to another folder, or finding another folder
  at its path, sets Edits and Sandbox back to Ask. On Windows a saved Sandbox mode opens as Ask. The
  headless agent has its own `--permission-mode` instead.
- **Unanswered cards.** A permission nobody answers for five minutes is declined, and the model is
  told that nobody was there, to take a safer route that needs no permission, and to say at the end
  what it skipped. The same call does not ask again in that turn. A question is left to the model,
  which picks the best option and says so; that is not your approval for anything destructive.
  Typing, picking or scrolling in a card starts the time again, for every card of the tab. A card
  that comes back when Switch restarts counts from when you first open its tab. The card says when
  it will settle, and the conversation shows "nobody answered".
- **No** can carry a reason, which the model reads.
- **Always allow** saves a command prefix or this exact command, all shell commands, a path pattern,
  one MCP tool or a whole MCP server, a web host, web search, or a folder outside the working one for
  Write and Edit. A rule holds for the tab's working folder. A `cd` in a command does not change
  which folder's rules apply. Remove saved rules in Settings › Native tabs › Permissions.
- **Subagents** ask through the tab, on cards that name them and offer the same choices. Rules and
  what you allow for this session are one for the chat and all its subagents, both ways, in the
  same working folder and sandbox. They stay over a model switch and end with a handover or a move
  to another folder. Waiting cards that an approval covers settle themselves.
- **Edits in another folder.** The card of a file outside the working folder offers the git worktree
  or repository around it, or the file's own folder where there is none. A home folder, a drive, a
  private folder and what holds one are never offered. In an approved folder `.git`, `.claude` and
  the other protected names, `.env` files and private places still ask, and links are followed again
  just before the write. A saved folder that leads elsewhere by now, through a link, is left out.
- **Links to files.** Write and Edit change the file a link leads to, and the link stays; Undo puts
  that file back.   Undo records the exact destination when a folder link resolves to a name that cannot be displayed uniquely. A file link whose target path cannot be saved in the log is refused before writing. What counts is where the file really is: a link to an ordinary file inside the
  folder is written without a question where such a file is. One that leads out of the folder, to a
  protected file or to nothing, or that has a protected name itself, asks. A card for a link names the
  file that will change. The answer holds for the file the link led to when the card came, also after
  a restart or when another window takes over the chat; a card saved by an earlier version holds for
  the file it shows when it comes back. A link that leads to no file and would not lead to a new one either, such
  as one through a folder that is not there, is refused without a question. If a link turns out not to
  lead to the file that was written, the file stays, Undo knows of it, and the agent is told where it is.
- **Files with other names (hard links).** Write and Edit replace the file they are given, so the other
  names keep the text it had, and the agent is told so. This is not refused: package stores such as
  pnpm's fill a project's folders with hard links, and writing in place would change the store and
  every other project. Undo puts the text back, but the file stays separate.
- **Files that changed.** Before a write the file must hold exactly what Read saw, also when its size
  and time are the same. A Read that failed, such as one past the end of the file, does not count.
- **Line ends.** Edit finds a place whatever its line ends are, counts all of them, and each keeps its
  own. Write keeps CRLF in a file that has only that. In a file that mixes both, a line that stays
  keeps its own, one that takes the place of another takes that one's, and a new line takes that of the
  line before it. An Edit that would leave the file as it is changes nothing and says so.
- **Text that is not UTF-8.** Read shows it with a note that some letters are not shown right, and
  Grep marks such letters with a replacement sign and says so. Grep also names such files when it
  finds nothing in them, since a pattern with a letter outside ASCII cannot match there. Write and
  Edit refuse the file, and tell the model to convert it into a copy, because Undo does not cover
  commands, or to write it in its own encoding, with an example for its shell. A UTF-8 byte order
  mark is kept. UTF-16 text is not read; the message names it.
- **Scripts of several commands** joined by `;`, `&&` or `||` are covered when every command is. The
  card lists the prefix of each. A plain `cd` or `Set-Location` into the working folder or an
  approved folder needs no rule, and `git -C <that folder> commit` counts as `git commit`. A command
  saved as this exact command holds in the working folder only. A script that goes to a folder that
  is not approved is saved as that exact script. Pushes, deletions, shells, interpreters, runners
  and commands that run a program named in an argument (`git rebase --exec`, `git bisect run`) are
  never covered by a prefix, and scripts that cannot be split into plain commands ask each time.
  The same holds for PowerShell's commands that write, move or send (`Set-Content`, `Copy-Item`,
  `Invoke-WebRequest` and the like, with their aliases) and for the forms of git that throw work
  away: `git restore`, `git reset --hard`, `git clean`, `git stash drop` and `clear`, and
  `git checkout` or `git switch` with files or with an option that forces. `git checkout main` and
  `git reset --soft` still fall under their prefix. A one-word rule for such a PowerShell command
  from an earlier version is switched off, which the window says once.
- **Allow all tools in this folder** is a saved rule from before the modes. It still holds in every
  mode where it was saved, and the Mode button then says "all allowed"; the tab's menu shows it, to
  switch it off. In Sandbox mode it lets WebFetch, WebSearch, WebResearch and MCP tools run without asking, and
  commands stay in the sandbox. In Ask and Edits mode it runs commands
  with your rights and without a sandbox — including redirections, variables, substitutions, loops,
  heredocs, here-strings and multi-line scripts. The check of the command text is a help, not a
  wall. Changing a switch or saving a rule immediately releases matching calls already waiting for
  approval (including in subagents). Calls still ask — with a one-line reason on the permission
  card — when they contain a dangerous command anywhere in the script, touch a private location
  (`~/.ssh`, `~/.aws`, `~/.gnupg`, browser profiles, or Switch's settings folder), write or
  redirect into a protected project file (`.git`, `.mcp.json`, `.claude` outside
  `.claude/worktrees/<name>`, `.agents`, `.vscode`, `.cargo`, etc.) or outside the working folder
  and allowed folders, read a `.env` file (not `.env.example`), or cannot be analyzed (`eval`,
  `iex`, a command name from a variable, or malformed syntax). **Always allow** and saved command
  prefixes stay as strict plain-command rules.
- **Auto mode approval.** When a Bash command needs approval in Sandbox mode, you can allow it once,
  allow it for this session, save a rule if the existing safety checks allow it, or reject it. In
  every mode that asks, a web host, web search and a folder outside the working one can be allowed
  for this session too, and so can a command whose rule would be longer than the 1,024 bytes the
  settings keep, which has no **Always**. Approval keeps the command, folder, sandbox and network access shown when it asked. The
  headless agent declines calls that need approval. On Linux, a sandboxed command can change
  the permissions of files you own outside the project. Landlock still blocks writes to their
  contents.
- Git keeps its configured SSH command. Native Bash adds BatchMode to recognized OpenSSH commands inherited through GIT_SSH_COMMAND.
- **Conversation.** Switch feeds the masked conversation in memory to the same transcript
  reader used for Claude chats. The current turn adds live steps over the saved rows.
  Running commands show elapsed time, even when no text arrives.
- **Panels.** Agents combines subagents and worker jobs, and Shells has the background commands.
  Both put active entries first and sort by recency. New entries above the visible cards
  keep the reader’s place. Click a subagent, worker job or workflow to open its box in place, and
  click its head to close it. The box stays open when the agent ends. It shows what is known of the
  model, effort, folder, status, times, last tool and ID, and the start of the latest or final text.
  Its buttons are **Open** (the conversation or the job’s page), **Details** or **Full result**,
  **Show call** while the call is loaded, and **Message** and **Stop…** while it runs. Stop… asks in
  the box first. A workflow’s agents have neither: use the workflow’s own buttons.
- **A subagent’s page** (**Details** or **Full result**) has the same layout as a worker job’s: facts,
  usage and result, with **Open transcript**, **Message** and **Stop agent…**. Usage covers the calls
  since its latest start in this window. A subagent from an earlier opening of the chat shows none.
  While it runs, the page shows the end of its latest text.
- **Message a worker job.** A running job’s page has a message box when its bridge accepts messages.
  The text goes through the job’s own bridge, whichever chat started it. Switch says **Sent**, **Not
  sent** (it did not reach the worker; **Retry** is safe) or **Not confirmed** (the worker may have got
  it, so check its output before you send it again), and keeps the draft unless it was sent. A
  queued job, and a job whose bridge does not offer it, has no box.
- **Other jobs.** Choose **Agents › Other jobs** in the main menu to see and stop jobs without a row in
  the chat, such as those of a closed or deleted one. The side panel has no button for it.
- **Links and running work.** Paths in answers, sent messages and tool rows are links by the rules
  of Claude Code chats (`docs/DESIGN.md`), relative ones from the tab's folder. A thread of the
  conversation's own checks the disk (`view/model/memory_files.rs`). A file outside the folder opens
  only while a Write or Edit of the chat allows it: an undo takes that back at once. As in Claude
  Code chats, a click never waits for the disk: the file opens once its drive answered, unless you
  clicked another one meanwhile, and Switch says so when no answer comes within 10 seconds. A Task
  row opens its subagent. The working line's count of running subagents and workers opens a list
  of them. Either opens inside the chat. The line stays for a
  worker that outlives the answer. What ends while the list is open stays in it, dimmed. Escape,
  a click elsewhere or leaving the window closes the list.
- **CLI sign-in:** Commands run without provider key variables. If a CLI uses one of those variables
  to sign in, set up that CLI's own sign-in or credential mechanism before using it from a native tab.
- **Sandbox mode** (auto mode) runs commands in a sandbox on supported Linux and macOS systems, picked per
  tab in the tab's `⋯` menu or switched on in Settings › Native tabs › Permissions for the tab shown. Linux needs kernel 6.2 or later. On Linux and macOS, commands can read almost all your files, including browser profiles,
  SSH files and Switch's own settings and sessions, and can write in the project and shared
  temporary folders (such as `/tmp`), plus any extra build-cache folders you explicitly allow in
  Settings › Native tabs › Permissions. With full network access off, macOS commands may still reach
  [known package and Git sites](NATIVE-WINDOWS-SANDBOX.md#the-site-list) and exact hosts you add.
  Linux blocks the network. Windows Sandbox mode stays locked pending VM validation.
  Full network access allows sending data anywhere and accepting connections. Turning auto mode off
  resets network access. Commands that need outside services or touch private settings ask first.
  A saved command rule does not by itself move a command outside the sandbox. Refusals report a
  structured platform-accurate explanation across foreground, background, timeout hand-over, and
  preparation errors without repeating the same refusal card in a loop; clicking **Always** on a
  refusal card can save a separate "always run outside the sandbox" rule for each non-shell command
  prefix of the script (shown and removable in Settings). No other saved rule lets a command out of
  the sandbox, on any system. The choices **for this session** and **don't ask again** say what they
  cover: commands starting with a named prefix, or this exact command. `git push` is never covered
  by a prefix, so an approved push does not let a later `--force` through. An **Always** prefix also
  lets through a script whose every command starts with an allowed prefix. [Windows auto mode](NATIVE-WINDOWS-SANDBOX.md) remains
  unavailable pending disposable-VM verification and owner approval; its availability check runs
  off the window thread only when a user first switches it on.
- **What Sandbox mode asks about.** With full network access, WebFetch, WebSearch and WebResearch
  run without asking. MCP permissions remain separate. A forced delete runs unasked where every path it names is written out
  and lies inside the writable folders. It asks for the project folder itself, a protected file, a folder
  with a repository in it, a path the script does not show, and a relative path after a change of folder,
  unless `&&` alone joins the commands and the folder is there. It also asks where the script uses `xargs`. Programs that reach past the sandbox
  (`docker`, `systemctl`, `osascript`) ask where they are run, not where a text has their name.
- **What commands cannot change in Sandbox mode**, in the project and in the extra folders:
  - `.git`, the hooks folder that `core.hooksPath` names (in the repository's, an included or your own
    config) and included config files; and `.claude`, `.codex`, `.agents`, `.opencode`, `opencode.json`,
    `.mcp.json`, `.vscode`, `.idea`, `.cargo`, `.husky`, `.githooks` and `.envrc`, as for the Write tool.
    At the top these are protected before they exist. Deeper, what exists is; not the settings of installed
    packages (`node_modules`), and a new one can be made there (on macOS no new `.git`). A folder with
    more than a million files, or 512 of these, is refused: the command then has to run outside.
  - So `git add` and `git commit` ask to run outside. Inside they are not safe: with the index writable, a
    command can enter a folder of its own as a submodule, and the next `git status` outside runs the
    `core.fsmonitor` program of that folder's config.
  - **Linux** can protect a place only by closing the folders above it: the project folder, and each
    folder that holds something protected. What a command does to ordinary files directly in these,
    Switch does for it (make, change, rename, remove), so `sed -i` and lock files work. It refuses the
    protected names, and those that make a folder a repository without a `.git` (`HEAD`, `objects`,
    `refs`), for as long as any process of the command runs.
  - Folders and links directly there a command cannot make, rename or remove (`mkdir dist`, `cargo clean`),
    since Linux gives no rights to a new folder once a command runs. `target` and `node_modules` are made
    before a command that runs Cargo or a Node package manager. The same goes for files when a process has
    detached itself on a system that forbids looking into it.
  - On Linux, Landlock blocks writes to protected file contents but does not block `chmod` inside
    `.git`. A command can change permission bits, including whether a hook is executable. The Git
    check includes hook permissions.
  - On Linux no command can run in a project inside `/tmp`.
  - Build caches you allowed, and the temporary folders, are not protected.
- **Git outside, in Sandbox mode.** A command can still make a new repository in a subfolder, or put the
  files of one there, and Git would run the programs its config names. The Git check runs only in Sandbox mode.
  Before a Git command runs outside, Switch looks through the project and the extra folders. The card
  names each repository that is new or changed since you approved it. Saved and session approvals
  wait for that answer. Switch scans once for the decision and again just before launch. In a Linux
  debug build a 66,970-entry project took 90–175 ms per scan across nine runs. Past a million entries
  or ten seconds Switch explains the limit and asks each time. It covers Git, `gh` and scripts that mention Git. It cannot cover
  Git in your own terminal or editor, nor programs that run Git by themselves, such as a build.
- **Local services in Sandbox mode.** Linux blocks creating Unix sockets even for a program’s own
  use. This can break Python 3.14 multiprocessing, `psql` over a local socket and Nix. The
  `socketpair` call still works. The network switch does not change this. The Linux filter sees the socket
  family, not the destination. A general socket grant would also expose Docker, D-Bus and SSH agents.
  Commands that explicitly name a protected service such as Docker already ask for access and can
  reach services inside the sandbox once approved. That approval permits other Unix sockets too.
  On macOS project sockets work, but external services, the keychain and signals to other programs
  are restricted. Before Linux 6.12 a command can end your other programs.
- **Build caches.** Settings › Native tabs › Permissions offers the caches it finds (Cargo's build, `registry` and `git`
  folders, npm, pip, Go, Gradle), each with one click. The card for a command that could not write to one
  offers it too, and the agent then runs the command in the sandbox again. It holds for every tab. Code that
  a command puts into a cache can later run outside the sandbox, when you or another project build with it.
  `.cargo` as a whole cannot be added, and pnpm and uv are not offered, as programs run from their folders.
- **Background commands** show in the Shells panel (see "Background work").
- **Commands run unattended.** Input is closed, PowerShell is noninteractive, and common pager,
  editor, Git and SSH credential prompts are disabled. Pass required input as arguments or through
  an explicit pipe or redirection.
- **Nothing waits for ever.** A process is made apart from the turn. Stop, or the command's time
  limit, is heard meanwhile; on Windows a process that comes late is ended before it runs, elsewhere
  as soon as it is there. MCP servers have 30 seconds to start. A start that hangs holds up no other
  chat by itself, but Windows may make processes one after another, so other starts can wait for it. Grep and Glob give what they found
  after two minutes and say that it is incomplete. Checks of a call's folder have two minutes, so a
  dead network drive ends that call only. When the service gives nothing for two minutes, the working
  row says "No answer for N minutes", with the subagent's name if it is one; the retry limits are
  unchanged. Every piece of an answer counts, thinking and the text of a tool call included. Pings
  that only keep the connection open do not. Snowflake gives its answer whole, so a long one there
  counts as silence. A fault in Switch ends the work and says in which source file and line it was.
- **Long command output** shows the start and end, up to 50 KiB or 2,000 lines. Read can open the user-only
  cache log for seven days. At 200 MB per command, the log keeps the first and latest output
  and reports dropped bytes. Shell logs and background archives share one 2 GB user cache.
  Every Switch process shares that cache: when it stays busy for two seconds, the command runs and
  answers without a saved log.
  Cleanup protects command logs until their result can read the output.
  Saving stops if less than 5 GB of disk space would remain. The model still sees a bounded preview.
  Read, Grep and Glob can access a
  session's own command logs and its subagents' logs.
  Seven-day retention starts once each command finishes.
- **Undo** keeps a file if it was changed outside the tools between edits in the same turn. In a folder
  that tells `Notes.txt` from `notes.txt`, also on Windows and macOS, they are two files,
  and so are two files of one name in folders that it tells apart in that way.
- **WebFetch** reuses its HTTP client for up to one minute. The next call builds a new client
  and reads proxy settings again. A request in progress keeps its existing connection settings.
  Approval and redirect checks still apply. It reads one page of text, up to 5 MiB, within 30 seconds,
  and gives the model at most
  100,000 characters, and says when it cut the page. It cannot sign in or run scripts. A redirect to
  another host, to another port or from `https` to `http` is not followed: the model is told the
  address and has to ask for it.
- **Pictures and PDFs.** Read and the conversation history follow the same picture rules.
  Custom endpoints may send pictures to model aliases the catalogue does not know.
  Catalogue providers require confirmed picture support. Text-only models see an omission
  marker for pictures. Read accepts PNG, JPEG, GIF or WebP files up to 5 MiB.
  It extracts text from PDFs up to 16 MiB in a separate process
  with an eight-second deadline and a 384 MiB memory limit (a cumulative allocation budget on macOS). Use `pages` with a page
  number or range such as `3-8`, up to 20 pages at a time.

**SessionHistory** searches earlier messages for words or reads a numbered range. It returns
up to 12,000 characters at a time, with an offset for the next page. It only sees this conversation
and subagents registered in this session by their Task call ID. It takes no file path and never
asks for permission. Search and read return only model-visible text with the endpoint key redacted. Undo removes access to discarded subagents. Retrieved text is untrusted data.

## Background work

A wake probe first checks for pending news. Without news it skips file verification. With news it still checks the saved history and all other admission conditions.

The agent need not wait for a long command, a long call of an MCP server or a worker's job. It goes
on, or ends its turn, and is told when the work ends.

- **Subagents** wait by default. Task returns a subagent ID. When all slots are occupied, a new or resumed Task immediately reports the running names and the limit. Only workflows wait for a slot. Pass it as `resume` in the same open session for another turn with the original model, effort, tools and history. The Agents card shows the effort specified by Task, the agent file, the parent chat or the selected model. Older cards without that information show default. With `run_in_background` the answer comes as a notification, also when a slow call of the same step delays its saving. Permission questions still come to you. Stop ends these children too. The session file records which Task call started or resumed which subagent (`native-child` records, by the message's mark and the call ID), so a reopened chat lists its subagents and opens them to read. They cannot be resumed there. One without a recorded end was cut off and counts as stopped, and an end in a word this version does not know counts as stopped too. A record that could not be saved is written with the next message, and the tab says so. Undo takes the subagents of the undone turns away and Redo brings them back, to read.
- **Commands:** started in the background, or moved there when they reach their time limit (2
  minutes unless the call says otherwise, 10 at most). A moved command is ended after 4 hours; one
  started in the background may be a server and has no limit.
- **MCP calls** move there after 2 minutes, and are ended after 12 hours. They appear as **MCP task**
  rows in **Shells**. Click the name to jump to the call when it is in the loaded conversation;
  expand the row for output and controls.
- **Workers' jobs:** for each job that `run` starts, the tab waits in the background. The agent can
  list, message and cancel jobs meanwhile.

While a turn runs, the news goes in after the current step. When the tab is idle, it starts a turn,
and a small "Task notification" line in the chat says why. Endings close together make one message.
Text in the message box is not touched. You are notified at the end of that turn as of any other.

Stop or Undo during an automatic summary discards it. A handover you asked for goes on once its summary is written;
the new session then waits for you.

The tab can make up to 1,000 model calls after each message you write, summaries not counted. This includes calls by
subagents, goal rounds, reviews, the title request and scheduled continuations. The count starts
over when your message enters the conversation, including while a turn is running. Taking a queued
message back leaves the count alone. The count survives a restart or model change. Subagents
leave the last 20 calls for the parent to finish and report. The limit notice lists the calls by use. A turn started by background news counts towards the same limit and has no smaller one. At the limit the goal
pauses and the tab waits for you.

Nothing starts by itself after **Stop**, after a failed turn (an error, a used-up limit, the limit of
model calls), while a question or permission waits for you, while an undo is staged, or in a tab just
opened. The news then comes with your next message, or once the question is answered or the undo
redone. Work the agent ended, or whose end it has read, is not told of.

Messages that wait behind a turn come back as **Not sent**, in their order, when the turn is stopped
or fails: they would only meet the same failure. Send them again when the cause is gone. An error
that a retry gets past holds nothing. After the limit of model calls they are sent, as your message
starts the count over, and also after an internal fault that ended only the turn before them.

Permission prompts and turn endings are published after the session changes state. An answer or
new prompt can act on that state as soon as the pane receives the event.

Such a turn may do no more than any other: the same rules and questions apply. Output is passed on as
data, marked as not coming from you.

Each end reaches the model once, apart from what a summary written in parts repeats of it. A telling counts only when it is in what the model reads: what a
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
  when its notice is still visible. A start with no end is reported as lost. When the
  record of an end cannot be read (damaged, or from a later version), the agent is told that the result cannot
  be read and that it should not simply run the work again (`Ending::Unread`). A record without an ID counts for
  all work that had not ended by then. An end that was read stays, and a record of nothing known is skipped. The
  numbers of all IDs that the conversation or a record names are never given to other work; only a fork counts anew. The launching message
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
  only the time moved, the whole file compared off the thread.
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
- `BashOutput` gives the next 28 KB of what was not read. Keys are masked before paging.
  After a key change or handover, each requested range is checked again without rewriting the archive.
  A page the model received before a key was known stays as it was delivered.
  A possible key prefix waits until resolved. A long notice previews the end and
  leaves all retained bytes available to read in order, even across a gap in the archive.
  If an automatic wake cannot load the key, it retries once after a short delay. If that fails,
  the result waits for the next message.
- Subagents are not woken by background reports (`Config::wake` is off): their Task call is over once they answer. A
  command of theirs ends at its time limit, as before.
- The rules and much of the wording follow OpenCode (MIT): `packages/core/src/tool/plugin/shell.ts`,
  `shell/result.ts` and PR #63699, read at `c3a0e3dea16b`. Its issue #55981 (a report beside the
  answer to a question confused the model) is why answers come first.

## Workflows

For wide work (many files or items, or several independent checks of the same material) the agent
can write a plan and let Switch run it in the background, in place of starting subagents one by one
and reading every answer itself. Only the plan's result comes back into the chat. How it is built,
what was measured and what was rejected is in [NATIVE-WORKFLOWS.md](NATIVE-WORKFLOWS.md).

- **Asking for one.** Ask for the workflow itself: "Run a workflow to review these files, one agent
  per file." A small model at low effort needs it that plainly; asked in passing it has done the
  work alone or with subagents. To let the agent decide by itself, turn on **Workflows** at the end
  of the effort menu; the effort chip turns purple. It is off by default and kept per chat. The
  tool adds about 310 tokens to each request, 340 with Workflows on, read from the cache after a
  chat's first.
- **What a plan can do.** Find, search and read files and filter lines without a model, which costs
  nothing; start one agent, or one for each item of a list; run steps in order or at the same time;
  skip a step when an earlier one gave nothing; repeat steps up to five times; name a model and an
  effort for each agent step. A plan cannot run a command or change a file itself: an agent with the
  Bash, Edit or Write tool does that, under the tab's permission mode and with the same cards.
- **Its agents** get a few lines of instructions and only the tools their step names, none by
  default: what they are to read is put into their prompt. They are the tab's subagents: they wait
  for the same places (`/subagents N`), count towards the same 1,000 model calls, and Undo takes
  their file changes back.
- **Limits.** A workflow may start 6 agents and use 150,000 tokens (input not read from a cache,
  plus output) unless its plan says otherwise, 24 and 2,000,000 at most. A step that would not fit
  is not started, and a run that reaches a limit ends with what it has. The agent cannot lift a
  limit; **Resume** on the run's card gives the run its limits again.
- **In the Agents tab** a workflow is one card with its state, its tokens and agents against the
  limits, and its ID. Click it to open its box in place: the steps, each agent (a click opens its
  conversation) and **Pause**, **Resume** and **Stop**. Pause lets running agents finish and starts no new one.
- **When it ends.** A run that takes under 30 seconds answers in the call that started it. A longer
  one goes on in the background and the chat is told when it ends, like any background work. Stop
  ends every workflow, and none is told of.
- **Going on later.** A run that failed, was stopped or was cut off by closing the tab keeps every
  finished agent's answer in `<session>.agents/flow_<id>.json`. Resume runs only what is missing.
  Nothing resumes by itself in a reopened chat: **Resume** on the card goes on and tells the chat
  the result, and without it the agent hears with your next message that the run was cut off.
- **Saved workflows.** A plan in `.claude/switch-workflows/NAME.json`, in the project or in the
  user's Claude folder, runs by name with arguments.
- A model or effort change and an automatic summary wait for a running workflow. Undoing the turn
  that started one ends it and removes it; Redo brings it back, stopped.

## Plan mode

Choose **Plan** from the mode menu in an idle native tab. Finish background work and
pause any goal first. Ask the agent to inspect the project and propose a plan. It can
read files under your normal read permissions, search the folder, look up conversation
history and edit the plan. Saved grants do not enable commands, file changes, web
requests, MCP, subagents or workflows in this mode.

The plan appears beside the conversation. Edit the text and choose **Save plan**.
Both editors use the same revision. If the agent changed the text while you were
typing, **View latest and keep draft** lets you compare before restoring your draft.
Save before closing the tab. Switch keeps the saved document with the chat through
Undo, compaction, model changes and restart. It can hold up to 64 KiB.
A fork takes the last saved plan before the selected prompt. A native handover
in Plan keeps the saved plan. Save or discard pending edits before handing over.
Clear warns you if it would discard a plan draft.

Press **F7** to focus the plan and **Ctrl+S** to save. Use **Tab** or **Shift+Tab**
to move between controls and **Enter** or **Space** to choose a button. Accepting
requires a separate choice of how to start. **Esc** returns to the composer.

**Request changes** sends your reason back and keeps the chat in Plan. **Accept plan**
asks which permissions to use. **Start · Ask** or **Start · Edits** sends the saved
revision for execution. If a folder already allows all tools, the Start buttons
say so. Changing mode by hand starts no work. See [Plan mode](NATIVE-PLAN.md)
for record compatibility.

## Goals

Choose **Set goal…** in a native tab's menu. The tab starts work when idle. Each finished round gets a separate review. An answer that ends with `GOAL STATUS: WAITING` holds the review while work of the goal runs, and so does an answer without a status line while a subagent of the goal works, each for 20 minutes at most. `BLOCKED` pauses the goal and `MET` is reviewed at once, also while subagents work. Work from before the goal holds it only when the answer says that it waits and nothing of the goal's own runs, for the same 20 minutes. A missing result starts another round with what is missing. A blocker, a failed review, two rounds without progress or the round limit pauses the goal. The limit uses the goal setting in Settings › Claude tabs › Chat (five by default, counting the first round).

Use **Pause**, **Edit goal…** or **Clear goal** above the toolbar or in the tab menu. Pause leaves the current turn to finish. Stop pauses the goal, ends the turn and all subagents, and cancels any planned continuation. A command can finish in the background. Its result waits for your next message. Undo removes the subagents started in the undone turns. Questions and permissions wait for your answer as usual. Switch keeps the goal text in the session's marks and reopens it paused. Setting or resuming a goal after Stop starts a fresh round count and uses the remaining model calls. Work that ran when you stopped still waits for a message of your own, also inside the goal's rounds; work the goal starts itself is told as usual. A handover takes an active goal along and pauses the original's, unless the new session has one already. While a goal is active, the title request waits for it. At the call limit, **Resume with fresh budget** starts a new allowance. The estimated cost includes reviews at the reviewer's price.

**Settings › Native tabs › Models › Goal reviewer** defaults to the model, address and account the tab is using. A model change takes effect before the next round. Starting or resuming a goal uses the selected reviewer. It receives only the goal and bounded recent results as data in a separate request without tools.

## Usage limits

A busy gateway is not a usage limit: it has too many runs at once, or still answers an earlier request of the same conversation (`session_busy`). It refuses with a 429 that names a short `Retry-After` (up to a minute), and Switch waits and makes the same model call again, for the chat, for subagents and for a summary in the middle of a turn: the waits grow from one second to half a minute, never shorter than the `Retry-After`, up to ten minutes in all. A line under the message box says so, and Stop ends the wait. A 429 without `Retry-After`, or one that speaks of a usage limit, quota or credit, counts as an account out of usage. A refusal with `x-should-retry: false`, such as the gateway's 409 and 400, is shown at once and not sent again (two exceptions, both for older gateways: "Through claude-workers' gateway"). An automatic summary refused so waits until the conversation has changed.

After a usage limit, **Try again** continues the interrupted task. When the provider gives a reset time and Switch can identify the account, **Continue at HH:MM** schedules one continuation at that local time. The notice uses the provider’s time zone when given and local time otherwise. It shows the local date for another day. Past or unknown reset times and waits longer than eight days leave only Try again. Nothing is scheduled until you choose it. **Cancel**, Stop, sending a message or changing models cancels it. A repeated limit needs a new choice. A paused goal stays paused.

The saved tab carries the choice across a restart. If the tab is more than 30 minutes late, it waits for you to choose **Try again**. Reopening a conversation separately does not schedule anything. Switch checks the session, last failed turn, folder, endpoint, model and sign-in or API key again. A changed credential invalidates the choice. Anonymous endpoints offer only **Try again**. For gateways, Switch can identify the gateway credential only. A gateway must keep that credential tied to the same upstream account.

Explicit reset fields in provider errors, timestamps and Claude's local reset notices are supported. An ordinary retry delay does not count as a reset time.

## In the tab
- Native tabs retain unfinished answers and rejection reasons after the card closes. Choose **Review unfinished work…** in the tab menu to copy or discard them before restarting. Saved tab recovery skips old OpenCode tabs. See [OpenCode tabs](OPENCODE-CHAT.md).
- Task lists each endpoint model once. Its default is the current chat model unless a named agent specifies another. A child that names the chat model uses its live context window and available efforts.

- During a turn, queued messages join at the next step. An unstarted goal reserves the next automatic turn, so a reports-only turn cannot get ahead of it. If the final answer has no further step, the tab takes back the whole queue in order, including messages sent while a goal was replaced. A handover waits for those messages. While idle, the goal and messages keep their send order. Waiting reports leave the goal and usage-limit buttons available.

- Sign in again uses the active registration. Use another account and a sign-in after sign-out request a new registration with the same host ID. Each endpoint keeps its client and subject mappings in the credential store. A failed or cancelled browser attempt leaves the current grant in place.

- The chat key route uses the window keymap for the palette and New session. With the keyboard in a terminal or its drawer, Ctrl+K and Ctrl+N go to the program.

- A notification's head says what happened, then where. What happened is "Needs permission", "Question", "Finished", "Finished, 2 still running" (commands and subagents that go on after the turn), "Stopped", "Paused" (the limit of model calls) or "Failed". Where is the name you gave the chat, else its project's folder. The name can also come from a chat you named and then handed over or copied. A name that Switch suggested for a handover or copy is not used. A worktree under `.claude/worktrees` counts as its project. The automatic name is never in it. A long name is cut to what Windows shows. The body has the first waiting question or permission, the failure or the start of a plain-text answer. Switch masks both before display. Turn off ‘Show native chat text in notifications’ to get "Waiting for you" as the body.

- After the writer answers, Switch adds live command and subagent IDs and recent worktree, branch and commit names found in successful Git tool exchanges. Switch reads plain commands using the Bash or PowerShell parser for the platform. It records a worktree creation only when the command’s success follows from the exit status. For example, a later successful git status on a separate line proves nothing about the creation. Switch skips ambiguous combined output and accepts a starred branch only from git branch. This is a masked, bounded list of observations. It does not query Git or add those records to an outside writer’s request.

- After a run, Switch deletes the session identified by the JSON event, also on error, cancellation or timeout. At startup it looks for archived sessions older than a day with the matching title and agent. Cleanup is best effort. A missing ID, an older CLI or a failed deletion can leave a session until a later startup.

- Undo and Redo reserve the session from the request until the window gets the file worker’s result. Undo holds pending messages, including ones still being saved, even if staging fails. A handover also waits for Undo or Redo. After failure, Switch checks again for reports that arrived while it was busy. Children of kept turns may still write. The staged plan lists the prompt IDs whose writes must be refused, including late writes after those turns are discarded. Each new copy is synced and recorded with its length and checksum. A damaged copy leaves the current file alone. Copies from older logs have no checksum.

- A summary gets one request for each original part plus up to 24 recovery requests. A refusal lowers a saved window only with evidence of a smaller limit. A goal waiting without running work is reviewed after 20 minutes. Completed goals stay out of the saved marks.

- The chat and the phone view use the recorded exit code for commands that ran. Refused, blocked, stopped and timed out commands still show an error. Older results retain their original status. The model receives the same error flag and text as before.

- A pending model or effort change waits for running subagents. Finished reports can wake the current model on the same endpoint. Across endpoints they wait for the change. The chat shows the number of waiting reports and why they were held.


- Effort **Default** is the provider's own default for that model; Claude Code's `effortLevel` has no
  say. Where the endpoint's model list names a `default_effort` (read with **Read models**), the picker
  shows it, as in **Default (high)**. What is sent, per provider:
  - an Anthropic endpoint of your own: no effort. A Claude name the catalogue does not know, such as
    `sonnet[1m]` or `opus`, is also sent adaptive thinking, as the gateway otherwise thinks not at all.
    A known model is asked for thinking as it takes it; a model that only takes a thinking budget, and
    any other unknown name, is sent neither.
  - an OpenAI Chat Completions or Responses endpoint of your own: no effort, except for a Claude model,
    which the gateway would otherwise run without thinking: the advertised level, else `high`.
  - a provider from the list: no effort. Claude models that can think adaptively keep doing so.
  - a level written into a model's name (`o3-low`) is that model's default and is sent. A subagent
    whose agent file names an effort uses it.
  **Settings › Test** sends the request a tab on Default would.
- After signing out of ChatGPT, the picker says **Sign in to ChatGPT**. Switch keeps
  the endpoint in Settings and stops refreshing its models until sign-in. A temporary
  error reading the account does not count as signing out.
  Opening the picker checks every ChatGPT account again on a worker, including those
  previously signed out. Saved reviewers and search models stay visible as unavailable.
  Sign-out clears the active record before revocation. A rotation can only replace the
  grant it started with, checked under the credential writer lock. Windows adopt a newer
  rotation of the same registration in place. If saving fails, the running tab keeps the
  rotated credential and retries against the last saved version. After sign-in, idle tabs
  reconnect automatically only for the same known user and workspace. For a different or
  unknown identity the draft stays in place until you choose a model in that tab.
- The chat's model names it once, in a small request after the first turn, which counts in the chat's
  cost. No other request is made for a name. When that model writes a compaction or handover summary,
  the same request asks it for a `title` of the present work: at most eight words, in your language.
  Switch takes it off the answer, so the summary is the same with or without it, and it becomes the
  chat's automatic name, or the new session's after **Hand over to a new session**. In a summary in
  parts, only the last part's request asks for it. A missing or unusable title changes nothing.
  If the whole answer cannot be read, the usual second try no longer asks for a title. The tab
  and the sessions list show the new name at once.
  - Summaries by the handover writer in Settings (OpenCode or Claude) bring no name, and neither do
    those the tab's model writes from the outside evidence only, after its key or endpoint changed.
    The name then stays as it is.
  - A name you gave, in Switch or as a `custom-title` record, is never replaced, also when it comes
    while a request runs, and the model is not asked to name such a chat. A handover in the same tab
    gives it to the new session. A name that Switch saved for a copy or a handover to a new tab is
    not replaced either.
- `/model` and the model picker move the tab to another model or effort once its turn is over.
  A worker reads the conversation while the old tab keeps the draft and file lock.
  Switch checks the file and the selected endpoint again before handing the writer over.
  A model picked while the tab opens is applied when the session is ready, including after
  **Try again**. The choice takes effect before a new tab sends its handover. A message already
  staged for sending finishes saving and sending before the model changes.
  A message goes to the endpoint, model and effort chosen when you sent it. If another one is
  chosen before it leaves, or the change is refused, it stays unsent in the tab and the tab says
  so. **Send now** sends it to the model chosen by then.
  Approvals and questions from a reopened session appear first so you can answer them.
- `/sessions` lists the folder's native sessions. They also show in the Sessions list and Ctrl+K.
- `/undo` and `/redo` put back the files Write and Edit changed, from copies kept per turn.
  This includes Write and Edit calls made by a subagent in that turn. Bash changes are outside undo.
  The tab asks before a send makes a staged undo final. A headless job reports that the undo
  needs confirmation and leaves it staged. Changes made by Bash commands are not undone.
  Undo lists every file it leaves alone because you changed it, and Redo does the same for files
  changed since the undo. This also holds after Switch closed in the middle of either. If you saved a
  file while the undo ran and Switch closed before it could save the undo's end, Redo names that file too.
- Undo and **Rewind** put the first undone message back in the message box, with its pictures and
  pasted text as cards. A custom command comes back as the line you typed. If the box has a draft,
  that stays, and the message waits below the conversation as **Undone message**. Undo again
  to go further back: the earlier message takes the place of the first unless you changed it. Redo
  takes the message out unless you changed it. Goal prompts, handover summaries, plan decisions
  and messages from other tabs do not come back. The history does not keep keys, so one shows as
  `[key removed]`. The box says when a key or a picture did not come back. In a conversation from an
  older version, its first message does not come back either: it could be a handover summary.
- Recovered drafts fill an empty message box. Extra drafts stay below the conversation with
  **Put in the message box** and **Discard**. They stay out of the send queue.
- `/subagents N` saves a limit of 1–16 in this chat, in a `native-subagent-limit` history record.
  New chats use **Settings › Native tabs › Models › Subagents at once**, initially 4. Lowering the limit
  leaves running agents alone. A workflow's agents take the same places.
- Use **Stop** in the agent row to stop just that Task. Open a running Task to send a message
  after the current step. The parent can use KillShell and SendMessage with its ID. Messages
  from the parent grant no permissions. If a message arrives during a final answer, the
  report keeps both that answer and the follow-up. A child message draft stays in the open pane.
- **Send without stopping** moves a foreground command or Task into the background. The agent
  also starts later Task calls from that same step in the background. Each later foreground Bash command
  waits for completion unless you move it separately or it times out. The agent reads queued text
  at its next step and receives the result when the work ends. For other
  calls the message waits. **Stop and send now** also stops the tab's subagents and workflows.
- Type `/tell` to list open native tabs in this window. Use `/tell NUMBER message` to wake an
  idle tab. On first use, insert `confirm ` before the number in the returned draft to send
  the exact text you reviewed. Each press sends one message. There are no automatic replies.
  A tab message identifies its source and cannot approve a request.
- Start a command with `!` in an idle native tab. It runs through the Bash permission and
  sandbox checks and returns its result without asking a model. A command started this way
  has a ten-minute timeout.
  In Sandbox mode it stays in the sandbox, so a command that must leave it, such as `!git commit`, fails:
  switch the tab to Ask first.
- `/mcp` lists the tab's MCP servers, and `/mcp allow NAME` lets one of the folder's
  `.mcp.json` servers run. If an allowed server fails to start, or stops and cannot reconnect, choose
  **Retry** in Details → MCP or type `/mcp retry NAME`. This starts it in the background without sending
  a message to the model.
- `/compact` writes a summary and goes on from it in the same session (below).
- An answer streams into the tab as the model writes it. If the turn then fails before the answer is saved (the disk
  full, the gateway gone), the text stays on screen and the notice says it was not saved: copy it if you need it, as it
  is in no file. A turn that ends any other way saved what it streamed.
- Custom commands come from Claude Code's folders, `~/.claude/commands` and the project's
  `.claude/commands`; agents from both `.claude/agents`; skills from the places under "Skills". `$ARGUMENTS` and
  `$1` to `$9` work. Claude Code's `!` commands and `@` files stay plain text.
- The native tab menu offers **New native tab in a worktree…**. Name the checkout or use the
  suggested name. Switch starts a new branch at this tab’s commit and uses the project’s worktree
  location, falling back to `.claude/worktrees`. The checkout shows in the existing worktree inventory.
  If it has submodules, the new tab shows the command to initialize them in that checkout.
- Native chats use the same full rows as Claude chats. Click a file name to open it, or a Task
  to see its subagent. Hover over a mark at the right to preview a message and its picture count.
  Reduced motion keeps the marks still. Permission cards show the proposed change or arguments
  before approval. You can approve a file change without scrolling through the whole preview.
  You still need to review every listed resource. For other tools, including Bash and MCP, scroll
  through all arguments before approving. The choices apply to the scope named on each native button.
- Use **Rewind** to go back to a prompt. Choose **Branch** on a saved final answer to keep
  that answer in a separate conversation. Switch checks the journal position before branching.
  A streaming answer or a tool call cannot be used as a branch point.
- Choose **Branch** on a sent prompt. A new tab starts with the
  conversation before that prompt and puts the prompt in its message box. This also works across
  compaction. The new tab uses the same working folder and leaves project files as they are.
  The fork starts in its tab's permission mode and has its own live jobs. Earlier notices belong to the source and do not count as reads in the fork.
- In the Files panel, open a diff and click a line. Shift-click extends the range. **Add comment**
  appends a quote with the file, line range, and comment to the draft. Repeat to collect more comments.
  If the diff changes while you write, select the lines again before adding the comment.
- `/btw QUESTION` opens a temporary answer card. It can run during a turn and has no tools.
  It uses the current model context, including any compaction summary, and sends a separate
  request with the tab's model settings, its speed included, and without the conversation's gateway session ID.
  The card shows its input and output tokens. The tab counts the call toward its cost, and its
  context meter still follows the main conversation. The card says when earlier turns were
  omitted or tool results shortened to fit. Changing the model keeps the card. Closing the tab
  cancels the request.
- Type `@` in the message box to find a file or folder in the tab’s working folder. Tab or Enter
  inserts its relative path when results are ready. The picker skips ignored paths, limits the scan,
  and leaves file reads to the usual Read tool.

## Instructions

A native tab reads your instructions in the background when it opens and sends them with every
request. Model and effort changes and `/mcp allow` keep the instructions the tab started with.
The global file, the project's files and the project's memory are each read within three seconds. A
part that takes longer is left out and the tab says so; the others are kept, and a path that did not answer in
time is not asked again while the tab opens. A tab whose session could not be opened says what
went wrong, with **Try again**.

- **Global instructions**, your rules for every project. Settings › Native tabs › Instructions says which file is
  in use. Switch's own is `AGENTS.md` in its settings folder (`%APPDATA%\claude-switch` on Windows,
  `~/.config/claude-switch` on Linux, `~/Library/Application Support/claude-switch` on macOS). While
  it does not exist, `~/.claude/CLAUDE.md` is used. **Copy** makes it from Claude's file, **Create**
  makes an empty one; from then on Claude's is no longer read. You can also choose another file, or
  none. At most 32 KiB of it is sent, whatever the project's files take.
- **Project instructions:** the `AGENTS.md` (or, where there is none, `CLAUDE.md`) of the tab's
  folder and of each folder above it, nearest first, 64 KiB in all. They win over the global ones.
- **Project memory:** the index Claude Code keeps for the folder,
  `~/.claude/projects/<folder>/memory/MEMORY.md`, at most 25 KiB, when there is one. The tab says
  that it was loaded. The notes it links to stay on disk until the agent reads one. It is left out
  when Switch cannot tell that Claude's folder belongs to this project.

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
3. `skills` in Switch's settings folder (Settings › Native tabs › Instructions, **Open**)
4. `~/.claude/skills`

None of them has to exist. A skill of the project may not lead out of the project (a link), and
no skill is a private file: such a skill is not listed, and the Skill tool gives an error when a
listed skill's file was changed into one. Except in Open mode, a command that names Switch's settings
folder asks each time, also to run a script that comes with a skill kept there.

## MCP servers and the browser

Settings › Native tabs › Tools has Switch's own list of MCP servers, which can copy OpenCode's once. A
project's `.mcp.json` server runs only after `/mcp allow`, and waits again if its entry changes.
If a server disconnects, its next tool call gets one connection attempt with a 30-second limit.
A call interrupted by the disconnect is never replayed. The original tool list stays fixed for
the session.

**Chrome and Firefox in native tabs** turns on OpenCode Browse, when it is installed. Reading a
page and listing the tabs runs without asking. Acting on a page, opening or closing a tab and saving
a screenshot to a file ask, except in Open mode. The arguments of the call decide, and one that
Switch does not know asks.

## Web search

Add a search provider in Settings › Native tabs › Tools: SearXNG, Brave Search, Tavily or Exa. One is
used at a time, and a search gives 8 results unless the model asks for another number, up to 20. Brave, Tavily and Exa need a key, kept in the credential store. SearXNG needs its
address, and answers only once its `settings.yml` lists `json` under `search.formats`:

```yaml
search:
  formats:
    - html
    - json
```

With SearXNG selected, an empty or failed search tries the configured Brave service once.
A WebSearch grant covers that fallback. WebResearch has a separate grant. It sends the query
to Brave’s LLM context API to search and read pages together. If Brave is rate limited (HTTP
429) the tool reports that and tries SearXNG when configured. Both tools label third-party
material and limit the text returned. Removing a key changes the tools available in open tabs
and their subagents. Requests already sent can finish.

## Picture input

Each model’s explicit `capabilities.image_input.supported` value takes precedence over the
catalogue for that endpoint. An absent value preserves the usual lookup. Read uses the child’s
own model when a subagent opens an image. Refreshed reports apply to open tabs and their subagents on the same endpoint.

## Long conversations

While working, the agent can compact between model calls and continue the same request.
It waits for all tools, permissions and subagents in the step. It reserves at least a fifth of
the window for answers and tool results (64K on a 272K model). A rejected context gets one
retry after compaction. If two attempts to write the summary fail, work stops with the session
saved. Automatic handovers use the configured writer. Otherwise mid-turn summaries stay on
the tab's own endpoint, as they do in headless jobs.

Switch checks the endpoint, wire format, model and key or live sign-in before each summary
request, including retries and consolidation. A changed destination discards the unfinished
summary and restarts writer selection within a limit of two attempts. Retrying a held handover
leaves work paused by Stop until you send your own message. A new session checks the saved key
on its worker and builds the client before accepting the handover. It retries once if the store is
unavailable. The first turn uses that verified client. A later key change applies to the next turn. A changed
destination or a second failure leaves the handover in the outgoing list for review. After a refusal,
the next prompt or explicit retry reads the saved key again. Background notices are tracked separately
and take no space from the text kept for your instructions.

When the tab's own model writes a summary, it reuses the last request's instructions, tools and messages, appends
any exchange completed since that request, then asks for a checkpoint. The Findings section
carries exact numbers, names, paths, decisions and errors forward, including from the previous
checkpoint. Switch carries Findings forward with the conversation, including after a model or
account change. Outside writers receive their usual filtered input. Switch adds earlier findings
to their checkpoint locally.

If the full request exceeds the window, Switch splits the projected conversation into parts. This
uses the latest checkpoint, its retained tail, and the exchanges after it. Reopened tabs without
a live request use the same projection. If a part still has no useful fields after one retry,
the compaction stops. Findings get one quarter of the model's input allowance. Older lines give
way first, including across fallback parts. SessionHistory can find them in saved checkpoints.
A handover points to the source session for those older findings. Switch adds verbatim prompts
and answers after collecting findings, so pasted headings stay in the transcript. If the checkpoint body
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
automatic work if the model asks to run more tools. Switch saves the answer and marks those calls
as skipped. The explanation stays in the chat after reopening. Shorten the instructions or results,
or choose a larger window, then send another message. A completed final answer is shown and saved.
Background preparation leaves the last call for
the turn. The turn does not wait for it: a part that is still written when the turn ends is saved for the
next summary. One owner in the session (`compaction/preparation.rs`) says when a writer may start and what ends
it: never two at once, and none while a summary of the conversation is written, also one from the **Hand over…**
dialog. A summary that starts meanwhile lets the part under way finish, uses it and writes the rest itself. Stop,
an undo, closing the tab, a model change and a handover end the preparation, and nothing waits for it on the
window's thread. A part is used only for the exact text it was written from; an undo also drops what is being
written, and removes the saved parts once it is final if one was saved since the undone message. A writer that
fails, cannot be started, or twice gives a part without a usable field, is not tried again until the handover settings change or the tab is opened
again. One that was ended or found the saved parts in use tries again in the next turn. A summary waits for the
saved parts for up to three minutes, and Stop, closing and a cancel end that wait.
Stop also clears any compaction waiting for the end of this turn.
The Context panel splits out thinking tokens when the provider reports them. They are already
part of the output used for pricing and context size. The panel includes reported outside writer
tokens and costs in the totals. It shows
**not counted** when a writer gives no counts. Summary requests do not fill the tab's window.
The total includes what each subagent spent at its own model's price, separately listed under
**Subagents**. Their tokens do not fill the parent tab's window. Unknown prices keep the total
incomplete. Undo does not refund calls already made; a branch keeps charges from the copied part.
Older chats can recover charges from their saved child journals, but not costs that were never saved.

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
pauses. After four failed tries in a row it stops until your next message or **Compact**.
Reaching the handover point or getting a full-context error brings the next attempt forward.
Compaction and handover wait for a staged undo to be resolved. If another window has continued the conversation,
the tab asks you to close and reopen it before writing a summary.
Late titles are safe. **Hand over to a new session** in the tab's
menu goes on in a new session in the same tab; `/compact` and the menu's **Compact this conversation** keep their
short feedback.

When a ChatGPT account still needs to load, the handover waits. Once the destination accepts
the first message, Switch marks the saved note as opened and copies the active goal. A failed
open or a tab closed during loading leaves the note unopened and the source goal alone.
A folder-specific mode requires the same folder path and identity.

Before automatically sending a native handover, Switch checks the destination against the new
session's address, format, model and credentials. If the destination changed, the handover stays
in the outgoing list for review and manual sending. The message box keeps the user's text and
pictures in the new session. Reopening restores the draft and holds any saved unsent handover.

For long conversations with automatic handovers, an outside writer starts on finished parts in
the background. The session's `.parts` file holds those summaries and intermediate merges.
A growing final part waits for compaction. Short conversations make no background requests.
Changes to evidence or instructions invalidate the affected parts. Switch checks the writer and
consent before sending each part. The tab's own model writes its checkpoint when compaction starts.

When you reopen a native chat, **Context** shows the size after the last counted answer in the
conversation you kept. A gateway can add up several calls, so Switch saves the size measured
for one call with the answer. An **≈** marks an estimate from the conversation, instructions
and built-in tools when the file has no reliable measurement. A dash means unknown. After a
summary the panel says **compacted** until the next measurement.

Opening a chat spends no tokens on a summary. The restored count is for display and the idle
warning. Automatic summaries, including background preparation, wait for a new answer.
If the endpoint caches conversations and the chat is large and idle, the same **Offer a handover
after a long idle** and **Idle handover from** settings as in Claude tabs apply. The endpoint's
**Wait for a cold cache** sets the delay. **Compact here** runs `/compact` in the same chat.
**Continue here** leaves the conversation intact and lets you send your draft. A new request
can bring the warning back after another idle period. Slash commands stay available.

At the handover point a summary lands at once. On a tab whose history stays cached between turns
(Claude and Codex through the claude-workers gateway, ChatGPT signed in, or providers using
Anthropic cache markers), an automatic summary may land earlier, from half the point, once the tab has been idle for its endpoint's
**Wait for a cold cache** (Settings › Native tabs › Models, under each endpoint beside its key). The wait
is each endpoint's own: a tab uses the wait of the endpoint it is on now, and one moved to another
endpoint by the model picker takes its token count and idle time along and waits that endpoint's
wait. Left on **Default**, it follows the endpoint's format: 55 minutes for Anthropic, 28 for
OpenAI-compatible and 30 for OpenAI Responses. These are estimates set just before the gateway
gives an idle conversation up (claude-workers 0.8.5: 59 minutes for Claude, 30 for Codex and Antigravity), so its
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

Each native conversation on Messages or Chat Completions sends a `model-gateway-session` header (the gateway refuses it on Responses), so the gateway can keep one
Claude process, and its cache, per conversation. A summary or handover changes the history sent to the model, so
it starts that process again.

The gateway holds a run open while a tool works, and after Stop for up to half an hour. A request that
holds that call's result but comes from another conversation, API format or kind of model is refused
(409 `tool_results_scope_mismatch`). So Switch sends the calls that are only history for a request
under other names (nine letters and digits, the call and its result alike; `provider/call_ids.rs`):
those made on another connection or model, the last round a fork took over, and the last round before a
side question. The rounds before keep their names, so the start of a side question comes from the
conversation's cache. The saved conversation keeps the names the model gave, and going back to the first
model uses them again.
Providers from the list are sent the original names. claude-workers up to 0.8.6 ends the stopped run only
for a request that names its call. When it refuses the new names after a change of model on the same
connection, Switch therefore asks once more with the original ones. Those versions still refuse the first
message after stopping in a tool, asking another API format or an Antigravity model and coming back,
until that run times out; pull request 69 ends the old run instead.

A session answers one request at a time. A message ends the summary that is being written beside the
conversation, automatic or asked for with `/compact`, since it could not be used any more. The gateway can
take a moment to notice that a request was given up, by this or by Stop. Pull request 69 then answers 429
`session_busy`, which Switch waits for. Versions up to 0.8.6 answer 409 with `x-should-retry: false`, so
for 15 seconds after giving a request up Switch tries that one refusal again, up to three times.

Each summary in the middle of a turn starts two new processes, one for the summary and one to go on
from it. Both are read almost uncached; the calls after it use the cache again. **Measured 2026-12-22**
with Claude Code 2.1.354, Haiku 5.5 and pull request 69's gateway (`0fb2535`), in a turn of eight files
with a window of 24,000 and three summaries: requests of 9,700 to 11,800 tokens became 7,400 to 8,900,
about 1,600 of them cached, and the next user message had 12,400 of 12,500 cached. The turn's usage
added up to 122,000 input tokens. That is what it cost, not the context, which was about 12,400: the
window shows the newest call's size. claude-workers 0.8.5 went through the same trial.

Since claude-workers 0.8.5 the header also continues Antigravity conversations, for 30 idle minutes by
default, without a process waiting between turns. 0.8.5 itself started again from the whole history for
native tabs, because oi-kit removes the line break at the end of an answer (`trim_assistant_text_whitespace`)
and the gateway compared exactly; 0.8.6 and later allow for it. **Measured 2026-12-22** on the same gateway
with `gemini-helium` and `gemini-4-carbon`: 82 to 86 % of each follow-up turn came from the cache, and
calls with text before them went on in the same run. Codex models were not measured.

- `agy` cuts a very long message (seen with a request of about 320 KB: `<truncated 126462 bytes>`).
  A fresh start sends the whole history as one message, so in a long conversation the newest messages,
  the question included, can be lost. 0.8.6 refuses such a request instead.

It also sends `model-gateway-usage: response` in the Chat Completions format, so that a Codex or
Antigravity model's answers are counted one by one. For Antigravity this needs claude-workers 0.8.5 and an
`agy` that reports usage per step (1.6.1 does); the context is then the newest call's own size. Where
the gateway still gives zeros for an answer with tool calls and
the sum at the turn's end (older versions), the tab shows the average of the turn's calls as the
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
Changing the subagent limit, switching Plan on or off and revising the document
leave the tool definitions unchanged. The model receives plan updates after the prompt.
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

For Antigravity models use `--tokens 12000`: at the default size `agy` cuts the message, so the counts
stay near 48,000 however long the conversation is and the model never reads the question.

```sh
cargo run --release -p claude-switch-agent --example cache_trial -- \
  --base-url http://gateway:8080 --model gemini-4-neon --key-env GATEWAY_KEY
```

## Sessions list, details, handover, and Scout icon

Native agent sessions live alongside Claude Code sessions in the Sessions list, details pane,
conversation search, search by meaning, Quick Switcher, and command palette.

- **List & filters:** Native sessions participate in All, Running, Waiting, Pinned, Unseen,
  Hidden, and Archived filters, Recent/Projects/Threads/Topics grouping, pinning, hiding with undo,
  multi-select archive, and lock-safe deletion to the Recycle Bin (`.jsonl`, `.undo/`, and `.parts`
  are recycled while holding the one-writer `.lock`; `.lock` is never unlinked, and locked or open
  sessions cannot be moved or deleted).
- **Details & menus:** The details pane shows the model, endpoint, branch, timestamps, size,
  conversation stats and cost estimate, status banners, conversation preview, Handovers history,
  and Related sessions. Row and tab right-click menus match Claude sessions (omitting
  Claude-account-only actions), including **Continue in another folder…** from both closed rows
  and open native tabs (always reopening as a native tab).
- **Handover:** Open or closed native sessions can hand over through the shared handover dialog to
  a Claude Code tab (choosing account and agent), Claude Desktop (opens the chosen account with
the handover copied to the clipboard), Codex CLI, ChatGPT app, or another native
  endpoint and model. When handing over to Claude Code or another native tab, "Delete the original
  session afterwards" waits until the new transcript is confirmed on disk and the original's lock
  is free.
- **Scout icon:** Native tabs, list rows, details headers, and Quick Switcher hits display the
  embedded Scout icon at 16, 24, or 32 device pixels (matching 100%, 150%, and 200% DPI without
  smoothing) in light and dark themes. Working tabs animate Scout's 8-frame 1.5 s loop by
  repainting only the icon square while the window is visible, and show the static reduced frame
  when Animations are off.

## What is sent where

- Each turn goes to the tab's endpoint. The header for claude-workers' gateway goes only to your own
  endpoints, never to a provider of the list.
- Picture attachments use image parts. Non-image files and folders attached via drag-and-drop or
  **Attach…** are inserted as path references in message text. Models known to take only text get
  an image omission marker in replayed history.
- Pasted-text cards keep their byte ranges in the message's metadata on disk so they stay cards
  after sending and after reopening a conversation.
- When **Suggest the next prompt** is enabled in Settings › Claude tabs › Chat, a completed idle turn makes one
  tool-free request to suggest a follow-up prompt (accepted with **Tab** or click, never sent on
  its own).
- Goal reviews use the selected reviewer model on the tab’s endpoint.
- WebFetch fetches the address the model asks for, and WebSearch sends the query to your search
  provider and, when needed, its configured fallback. WebResearch sends the query to Brave and
  can fall back to SearXNG. Open mode and Sandbox with full network access allow both.
  When permission is required, WebSearch and WebResearch have separate grants.
- The handover writer in Settings receives assistant text, focus and tool categories. Only the
  session’s own model can also receive user text, arguments and results when it writes summaries.
- If you enable log-only permission reviews, the selected model receives tool categories and risk flags for new permission cards.
- Nothing else. Switch has no telemetry.

## Where things are kept

- Conversations: `<settings folder>/native/<folder>/<session>.jsonl`, in Claude Code's record
  shape, so Switch's own session tools read them. Only one session can write each file.
- Undo copies: beside the conversation, per turn.
- Subagents' conversations and workflows' states: `<session>.agents/` beside the conversation.
- Your global instructions and skills: `AGENTS.md` and `skills` in the settings folder.
- Keys and sign-ins: the system's credential store.

## Reviewed mode (log only)

The optional reviewer observes permission cards after the sandbox and saved rules have been
applied. It cannot answer a card, change a rule, or launch a tool. The setting starts off.

Choose a **Permission reviewer** in Settings › Native tabs › Permissions to opt in on that named
endpoint. Each new permission card, including a subagent’s, can use one paid call.
The tab can start at most 20 reviews, with a 10-second request timeout and a 2,048-token
requested answer limit including thinking. Gateways may not limit thinking. ChatGPT sign-ins send no output limit. Timeout costs use estimated tokens when prices are available. Stop, a changed endpoint, missing credentials or the model-call limit
can prevent a review. A review leaves a call available for the conversation.

The reviewer receives a fixed category and flags describing the tool, including whether
it requests outside access. The flags are hints derived from at most 4,096 bytes of a
masked command. No command text, filenames, page content or conversation is sent for
review. A tool-free request accepts only ALLOW or DENY. No reviewer answer changes a
permission. Only a user answer accepted for the displayed card completes a comparison.

Settings shows agreements and disagreements by tool category. Up to 200 decisions,
including those without a verdict, stay in `review-comparisons.json` in Switch’s local
configuration folder. A damaged or read-only record pauses paid reviews. Use Delete and confirm in Settings to clear the log. Granting a build cache is excluded from the comparisons. No command text, model reply text or API keys enter that file.
