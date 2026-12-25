# Changelog

## Unreleased

- Reading a provider's model list no longer fails when it is the first thing Switch does on the network after it starts.
- In native chats, subagents, worker jobs and workflows in **Agents** open in place with their facts, latest text and buttons. **Stop…** is inside the box and asks first. A subagent has a details page with its usage and result.
- Send a message to a running worker job from its page. Switch says when it was not sent and when the worker may have got it without confirming, and keeps the draft in both cases.
- **Other jobs** is now only in the main menu, under **Agents › Other jobs**. Ending a worker job is called **Stop** everywhere.
- Ctrl+Shift+T opens New terminal. Pick a shell and folder for a plain tab; changing the default is a separate action.
- Review handover puts the editable name and summary first. Pick where to continue below them, or copy, save or share the summary without starting a session.
- New session puts folders and search together, with Claude, Native and Codex options beside them. Claude CLI can start in a new worktree of the folder, made from its last commit, in the same subfolder. The tab has Chat and JSON mode and reopens after a restart like any other.
- Undo and Rewind in a native chat put your undone message back in the message box, with its pictures and pasted text. If the box has a draft, the message waits below the conversation. Redo takes it out again unless you changed it. You can also undo further back while an undo is waiting.
- A compaction summary in a chat is one closed line again. Click it to read the whole summary. Search in the chat finds text inside it and opens it at the match, and right-click copies it.
- Opening a line at the end of a chat no longer scrolls it away. The chat goes back to the end when you send a message.
- A copy of a native session keeps what the original spent.
- With a ChatGPT sign-in, chats and subagents can use the faster versions its model list names, such as `gpt-6.2-sol-fast`. The picker shows what the list says about speed and usage. Switch never picks one itself, and subagents of a fast chat run at normal speed unless one is named for them. OpenAI’s real list names these versions; answers at that speed are not yet tried with a real account.
- The native model picker, New session, Review handover, the summary writers, the goal and permission reviewers, and the question where an old chat goes on label gateway models by backend and hide floating Claude aliases unless already selected. Use **Read models** to refresh a saved list.
- Native Details opens on Tasks first when there are tasks and keeps the page you choose. In Shells, background MCP calls are labeled **MCP task**; click a loaded call's name to jump to it.
- Native tab tooltips say when a compaction or handover summary is being written.
- Retry a native MCP server that failed to start or reconnect from Details or with `/mcp retry NAME`. Calls and requests made meanwhile, also by subagents, wait for that start, so the server is started once.
- Native Context includes subagent spend at each agent's model price and shows their share separately. An unknown price leaves the total incomplete.
- Native Context shows thinking tokens when the provider reports them, without counting them twice.

- An “always allow” rule removed in another Switch window now stops applying in open native tabs. If native Settings is open, this happens when you close it or save a change.
- If a renewed ChatGPT sign-in cannot be saved, Switch tries again while idle. A signed-out tab keeps its place and asks you to sign in again.
- A provider’s key is deleted only after its removal is saved. **View command** hides keys passed to Docker servers.

- Reviewed mode can now compare your permission choices with a model’s suggestions on this PC. It starts off. The optional reviews use paid calls and never decide whether a tool runs.

- Idle native tabs skip the history check when no background news is waiting.

- Native Undo and Redo leave a redirected folder alone even when two names look identical. Writes to a link whose target name cannot be saved now stop safely.
- Open worker output and usage from **Agents** inside the chat. The separate Workers tab is gone. Finished jobs in hidden native chats stop blocking restart, and workers from approved project bridges can use their own state folders.
- Running commands show elapsed time in both kinds of chat. Native Details includes session files, outputs and shell controls.

- Native chats now show full message rows, linked file names and approval previews. Use **Rewind** on a prompt or **Branch** on a prompt or saved answer. In either kind of chat, hover over the marks on the right to preview messages.

- Settings opens on General and lets you search across pages. Claude and native tabs have separate groups.
  Open a native provider to manage its models. Test the OpenCode summary writer under Handovers and the worker bridge under Workers.

- OpenCode tabs have been removed. Save any unsent OpenCode drafts before updating. Switch skips those tabs silently and keeps previously converted native chats. OpenCode can still write summaries and search answers and run workers.
- Native tabs let you review and discard unfinished answers from the tab menu before restarting for an update.

- Native Sandbox mode protects Git metadata, worktrees and project settings. It asks before Git runs outside against new repositories and before deletes whose scope is uncertain. You can grant a build cache separately.
- On macOS, sandboxed commands with full network access off can reach known package and Git sites and up to 64 exact hosts you add. Linux keeps the network off in that mode. Windows Sandbox mode stays locked.

- A SearXNG search can fall back to Brave. WebResearch searches and reads pages in one call with its own permission. Removing the Brave key updates open native tabs.
- Native tabs and subagents use the endpoint’s picture support for each model. Text-only models receive a note in place of image data.
- Crowded tabs stay clear of the view buttons. Very narrow tabs show a status dot.
- Signing out hides ChatGPT models until you sign back in. Settings reports a failed endpoint removal.
- Notifications say what happened and where: “Finished · my-project”, “Needs permission · my-project”. A name you gave the chat comes in place of the project’s, also after a handover or in a copy. An automatic name is no longer used there, and neither is one given only with Claude Code’s own `/rename`. When a native chat’s own model writes a compaction or handover summary, it renews the automatic name in the same request. A name you gave stays, also when the chat is handed over to a new session in the same tab. Choosing a different model reads long conversations in the background.
- Choose Plan in a native chat to inspect the project without running commands or
  changing its files. Edit the plan together, request changes or approve the saved
  version and start it in Ask or Edits.

- Native chats remember their subagent limit. Set the default in Settings, stop or message
  one Task, and send a queued message while a command or Task continues in the background.
  Use `/tell` to message another open tab and `!` to run a command with the usual permissions.

- Reopened native chats show their context size, marking estimates with ≈. Large native chats warn before you send into a cold cache. Choose **Compact here** or **Continue here**. Opening a chat alone never starts a summary.

- On Windows, Housekeeping can move clean, idle Git worktrees to the Recycle Bin. The question says which
  commit and branch each one equals, where that is merged, which ignored files are in no commit, and
  how to get the worktree back. A branch counts as merged when your main branch or the remote branch
  it follows holds it, so a local `main` that is behind no longer matters after a fetch. Amended and rebased
  branches can go too. A tab in a different registered checkout does not block the whole repository. A
  worktree that stays says why, with the file, folder or commit it is about.

- Native subagent cards show the effort chosen for the task, including after a resume or restart.

- New Claude Code versions can be approved sooner: when a version fails the daily check only because the check's own tests are out of date, the tests are now corrected, checked against the real Claude Code, reviewed and merged automatically, without a new release of Switch. A version that needs a fix in Switch still waits for one.
- Native tabs can run workflows. The agent writes a plan of steps, Switch runs it in the background, and only the result comes back into the chat. Finding, searching, reading and filtering need no model, and each agent gets a few lines of instructions and only the tools its step names, so wide work costs about a third of the same work with subagents. Every workflow has a limit of agents and tokens that ends it with what it has. The Agents tab shows its steps, agents and usage with Pause, Resume and Stop, and a run that was cut off goes on without repeating finished agents. While a workflow runs, its card says next to the limits what it is expected to take at the least, for example "expects 4 to 6 agents, 40.0k tokens or more". A workflow you stopped or paused on its card goes on only when you press Resume there. Turn on Workflows at the end of the effort menu to let the agent start them by itself; otherwise it starts one only when you ask.
- A native tab no longer stops after 40 steps when a finished background job set it to work, which could end a goal in the middle of the night. Only the limit of 1,000 model calls since your last message is left.
- A successful command after a failed Git worktree creation no longer makes the summary say the worktree was created.
- A handover to a ChatGPT account still loading in this window sends once and carries its active goal. New tabs, forks and worktrees keep the chosen mode for the matching folder.
- Clearing a reported context window lets Switch check the catalogue again, even for sizes saved by older versions. Clearing a corrected entry replaces the earlier mistake. An older version saving the same settings can no longer bring back a cleared size as a report.
- Clearing a typed context window restores the last size reported for that model, even after a restart or removing and adding its name again. Without a report, Switch checks the catalogue and lets effort variants follow their base model. Editing another size no longer cancels the check.
- Automatic model checks keep the list if the endpoint is unavailable or returns no models, and skip unverified addresses. Chats and subagents keep known sizes even if only one account lists the model.
- When repeated summaries free too little space, the chat saves the last answer, skips its tool calls and explains how to continue.

- Opening native sessions makes fewer copies of long conversations. Command previews use a smaller
  rolling buffer for large bursts, and repeated WebFetch calls can reuse an open connection.

- Restored ChatGPT tabs share one credential lookup. A damaged sign-in can be replaced or removed. Switch shortens long sign-in links and reports a browser launch failure.
- Waiting reports leave goal and usage-limit controls available. If a turn ends before it can take a message, a goal set before that message starts first.
- Undo holds queued messages even if it fails. Workers from earlier turns can still edit their files. Background reports can wake the chat again after a failed Undo.
- Native summaries keep Windows Git paths intact and avoid treating commit messages as branches.

- Task lists the chat’s own model and names it as the default, including after a model change.
- A message can steer the running turn even while a goal waits. The goal takes pending background reports into its first turn.
- ChatGPT endpoints offer Use another account and Cancel. Switch checks the new sign-in before replacing the current one and reports unconfirmed sign-outs.
- Ctrl+K opens the palette and Ctrl+N opens New session in chat. With terminal focus the palette shortcut is Ctrl+Shift+K.
- Native notifications show what needs attention and how much work still runs. You can hide the text in Settings.
- Native summaries keep running work IDs and recent Git details.
- Switch removes the private OpenCode sessions it creates for handovers and search.
- A long subagent title wraps on permission cards. Allow becomes available after the whole scope has been visible.
- Opening a subagent closes the parent’s Undo card.
- Undo and Redo run in the background. They count files left alone separately and check saved copies before restoring them.
- A native chat can summarize more than 24 excerpts. A large request no longer shrinks a correct context window. Messages keep their order at a permission card, and a command held by a model change returns to the box.
- Goal reviews explain failures and stop waiting after 20 minutes. A met goal stays complete after reopening.
- Stop also tells an active MCP server to cancel. Send now leaves a turn alone once it has taken the message.
- Native tabs show a command’s nonzero exit code without marking the command as failed.

- A pending model change stays visible with Cancel. On the same endpoint, the current model can hear about completed work while other subagents are still running.
- A native tab whose handover writer prepares summary parts in the background no longer shows a finished turn as running while a part is written, for up to two minutes. Permission cards and your waiting messages come at once too, and Stop no longer marks the finished turn as stopped.
- Messages waiting behind a native turn that failed are kept as "Not sent", in their order, instead of each being sent into the same failure. In a headless job the failed turn's result counts them in `unsent_user_messages` and names them in `unsent_user_message_uuids`, those already read from stdin included.
- A headless job that failed or reached `--max-turns` no longer starts again when a background command ends, and that end no longer starts the count of model calls over. Once stdin has closed, such a job ends at once, and its result is the last event.
- A resumed headless job no longer gives a background command the ID of an earlier one, which could hide what the new one wrote from the model. When a summary shortens the conversation of a headless job, the model still knows how a background command ended.
- One unreadable record of background work no longer keeps a saved native session from opening. When it was the record of how a command or call ended, the agent is told that the result cannot be read, not that the work was lost and should be started again.
- In a native tab, undoing a turn also ends the background summary of it and removes what was saved of it. A handover writer that does not start, or gives no usable summary, is not tried again and again beside the turns, and changing the model no longer waits for one that is slow to end.
- After you replaced an API key on Windows, a native tab could go on sending the old one, or none, until you reopened it: Credential Manager shows the old key for up to about a quarter of a second after a save, and a request made just then kept it. Switch now uses the key it saved. The same holds for search keys and ChatGPT sign-ins.
- Closing the window while an API key is still being saved, or when it could not be saved, no longer loses the key silently: the window stays open once and says why and for which providers, also over Settings. The form of a new provider keeps what you typed, the key too, until the settings have it, and takes no second provider meanwhile. **Restart to update** waits for a key that is being saved.
- A new endpoint or search provider can no longer have a name that differs from another one's only by case: Windows keeps one key for both, so the second key replaced the first. **Sign in with ChatGPT** no longer gives such a name either, and removing an endpoint leaves a key that another one still uses. A new endpoint's name cannot begin with `provider/`, `search/` or `chatgpt/`, under which other keys are kept.
- On Linux, saving a key no longer writes over a key file that is damaged or cannot be read, which lost every other key in it: Switch leaves the file alone and names it.
- Up in the empty message box of a native tab recalls your last message also while a permission card waits. It used to go into the card, where the next keys could decline it or allow every shell command.
- Native tabs no longer damage text files that are not UTF-8, such as subtitles in Windows-1254. Read says when some letters are not shown right, and Write refuses to replace such a file and tells the agent to convert it or to write it in its own encoding with a command. Grep now shows matching lines of such files; it used to leave the whole file out. It also names them when it finds nothing, because a word with letters such as ş or ğ cannot be found there.
- Write and Edit in native tabs change the file a link leads to and keep the link, and Undo puts that file back. They used to replace the link with a copy. A link to an ordinary file inside the folder can now be edited in Edits and Sandbox mode; one that leads elsewhere asks instead of failing. The question names the file that will change, and your answer holds for that file, also after a restart or in another window. A link that no file could be reached through is refused without a question.
- Write and Edit in native tabs no longer overwrite a change of yours that left the size and the time of the file as they were.
- Edit in native tabs finds every place in a file that mixes Windows and Unix line ends, and says when there is more than one; it could change the wrong one. Write keeps the line ends of such a file instead of turning them all into Windows ones.
- Grep in native tabs finds `$` at the end of lines in files with Windows line ends, and stops reading once it has as many lines as it was asked for.
- In native tabs, a command whose rule is too long for the settings (over 1,024 bytes) no longer offers "Always", which was gone after a restart. It can be allowed for the session.
- Undo in native tabs no longer mixes up two files whose names differ only in upper and lower case, in folders on Windows and macOS that keep such files apart.
- With Browse in native tabs, opening or closing a browser tab and saving a screenshot to a file now ask like any other action. They used to run without a question.
- In native tabs, "Always" on a PowerShell command that writes, moves or sends (`Set-Content`, `Copy-Item`, `Invoke-WebRequest` and the like) now covers only that exact command. A one-word rule saved earlier for one of them is switched off, and Switch says so. A saved `git checkout`, `git reset` or `git switch` no longer covers the forms that throw away changes, such as `git reset --hard` or `git checkout -- <file>`; one saved for `git restore` is switched off as well.
- In native tabs, a rule saved with "Always outside the sandbox" for one of these PowerShell commands, for `curl`, `wget`, `cp` or `mv` in PowerShell, or for `git restore` no longer holds: such a command asks each time.
- On Windows, Write and Edit in native tabs also recognize a protected file such as `.mcp.json` when its name, or that of a folder on the way to it, is written in another way that Windows takes for the same.
- WebFetch in native tabs says when it cut a page at 5 MiB, and no longer follows a redirect to another port or from `https` to `http`.
- The terminal keeps accents, skin tones and joined emoji with their character: `é` typed as two characters, `👍🏽`, a family or `❤️` is drawn, selected and copied whole, and Find marks it whole. Before, the mark was dropped or shown as an emoji of its own. In terminals and conversations, Find now takes `é` for the same letter written either way, and with whole words on finds a word right behind an emoji such as `⚠️`.
- A message with such a character in the middle, or with a flag, no longer waits for you to press Enter where Switch reads it back first: one of several lines or with pictures, one sent into a running turn or to a subagent. Claude Code draws only the first part of the character on its input line, and Switch took that for another text.
- When you stop a turn in which you sent two messages that look the same on Claude Code's input line, such as two long pastes, Switch no longer guesses which one came back: it leaves the text there and says so.
- A permission request with Chinese, Japanese or emoji text wraps inside its card and can be answered there. Before, a long row ran out of the card, which then sent you to the terminal.
- With Mica, the title bar no longer shows a small square on each side of the active tab, and pointing at the tab to its left fills that tab up to the curve.
- Some damaged JPEG pictures show the part that can be read instead of being refused.
- In native tabs, folder and file paths in answers, your messages and tool rows are now links, with the same rules as in Claude Code chats. A click on a Task row opens that subagent's conversation, also after the chat was closed and opened again. While subagents or workers run, also after the answer is complete, the working line shows how many: click it to choose one to open.
- A click on a file or folder in a chat no longer freezes the window when its drive is slow or gone, also in Claude Code chats. The file opens when the drive answers, and Switch says so when it does not.
- An automatic handover of a Claude tab now also lands in a chat that background reports keep waking. A finished summary is kept, also over a restart, and what came in since is added word for word instead of writing a new one, so another try costs nothing. New summaries come with growing pauses (at most five in the first hour, then one an hour), and Switch no longer gives up. The tab says why a handover waits, and the start log keeps the reason.
- At the hard limit an automatic handover goes with the last finished summary and everything that came in since. If the summary cannot be written, an earlier one goes instead, or after three failures the recent messages without one. If the transcript cannot be read, Switch says so and asks, rather than trying for ever. A damaged message with others after it is left out and noted in the start log.
- Automatic handovers of Claude tabs keep the newest messages word for word, and only the newest rollover note with what changed since. Of tool results, only failed ones and those the agent has not answered yet are copied; the others stay in the transcript. Values in tool calls, results and shell commands that look like credentials are withheld and marked, as a precaution: not every secret can be recognized. Turns you took back with a rewind are no longer handed over. An instruction you queued counts even when it arrived after the last rollover note, so that note cannot override it. The summary is written ahead while the chat works on, so the handover itself takes seconds.
- Automatic handovers of Claude tabs no longer wait while the window is minimized, or for a dialog left open for more than two minutes. This includes the permission to read their own saved file, also when Claude Code reads a long one in several parts.
- "Just before Claude Code would compact" follows Claude Code's present default: about 367K for models with a 1M context instead of 950K, and 167K for models with 200K instead of 190K. Window sizes saved under `opus`, `sonnet` or `haiku` are read for the models those names mean now.
- Housekeeping can now clean up handover notes, empty former worktree folders and, on Windows, cargo build folders. Filter the list by what can be removed, tick rows, a whole group or everything, and move them to the Recycle Bin after one question that names each path. Switch checks again after the Recycle Bin answers, so a newly tracked file or a handover that just came into use stays put. On Linux a move cannot overwrite another item in the Trash. A build folder stays when a session or tab Switch knows of works in a project that may build into it, when something in it changed in the last 24 hours, when it holds a Git repository or when a program has a file in it open, and the row says why. Git worktrees are only listed.
- On Windows nothing is moved to the Recycle Bin any more when that would push older things out of it for good: a session, duplicate or Housekeeping item for which the bin has no room stays, and Switch says so.
- A handover started with `claude-switch compact --open` that no window opened is offered again when Switch starts.
- Of two sessions with the same content, Clean up duplicates keeps the one you named.
- Clean up duplicates finds copies and unused branches it used to miss because of their name or Claude Code's own bookkeeping. It also lists sessions that are almost the same with what each has of its own, says how many were left out, and shows the reason when you click a row that cannot be ticked.
- The mouse wheel scrolls the model list and the other pickers in native and OpenCode tabs, the accounts list and the quick switcher the right way round. On the Appearance and Terminal settings pages the scrollbar stays on top of the palette cards.
- Native tabs now use the configured Chat composer bar (Model, Effort, Context, Mode, which changes the tab's one permission mode, Handover, Clear with running-work confirmation, `/` commands with pinning, Details, and fixed Send/Stop slots, folding into an overflow menu at narrow widths), Up/Down prompt recall (from the first or last line as it is drawn; Ctrl+Z brings the draft back with its cards, files and pictures after you edited or sent the old prompt) and Ctrl+R search, local slash commands (`/compact`, `/clear`, `/new`, `/context`, `/permissions`, `/goal`, `/tasks`, `/effort`, `/model`) with argument choices and mistyped-command guards, non-image file and folder path attachments, Shift+Enter markdown list continuation, Ctrl+Shift+C transcript copy, welcome starter pills, Set/Edit goal in the composer context menu and command palette, persistent pasted-text cards across send and reopen, and Tab-accepted next-prompt suggestions following Settings › Chat.
- A question for an MCP tool that comes back after a restart runs only the tool of the server that asked. If that server was changed or removed meanwhile, the call is declined and "Always" saves nothing.
- An idle native tab stops writing its automatic summary after four failed tries in a row, instead of paying for it again and again. Your next message or **Compact** starts over.
- Closing a native tab, Close others, closing the window and restarting for an update now count running turns, subagents, background shells, worker and MCP calls and running goals as unfinished work, ask first and say what will end.
- Native tabs treat provider context-window refusals (across provider wordings) as the model's true limit: they remember a lower effective window for that endpoint and model, compact at once (splitting if the summary request itself is too long), retry once and show a one-line notice. A gateway's limit on the size of a request (HTTP 413) gets the summary and the retry but lowers no window. Per-model context windows in Settings › Native agent can override provider-read values and apply immediately on save or close.
- Delivered background task notifications now appear visibly in the compact transcripts of native tabs. When a Claude Code session with a goal waits on an open worker task whose bridge state file is already finished (no notification arrived), Switch notices and nudges the session through the existing goal nudge without waiting 20 minutes.
- Native goals now ask for the `GOAL STATUS: MET | BLOCKED - ... | WAITING - ...` last line and stay quiet without spending model or review calls while waiting for background work or the user. A shell the goal started and that still runs, such as a server, holds the goal only when the answer says that it waits; a subagent the goal started also holds an answer without a status line. Each such wait lasts 20 minutes at most, then the progress is reviewed. Work from before the goal holds it only when the answer says that it waits and nothing of the goal's own runs, and `MET` and `BLOCKED` are acted on at once, also while subagents work.
- A goal set in a native tab while subagents work is told to the model as soon as its own turn is over. It used to stay at "0 of 5" until the last subagent ended.
- Changed WebSearch and MCP settings now apply to already-open native tabs from their next request while leaving the tool list and live connections untouched when settings have not changed.
- A message in a native tab goes only to the endpoint, model and effort chosen when you sent it. If you choose another before it leaves, it stays unsent and the tab says so. A message sent while a model change waits for a subagent now waits for that change too.
- What a goal review cost is saved as soon as the reviewer answers, so closing the tab or changing the model right after no longer loses it.
- Native tabs can now change models while background shells or MCP calls are running: live calls and MCP connections carry over into the reopened session and the next request uses the new model. Composer undo history, scroll position, find state, panel choice and summed cost now survive model changes and tab reopens.
- Native tabs whose only live work is a subagent, worker job or MCP call now show as working on the tab strip. The working footer displays `"Retrying"` while a failed request is being retried, and timestamps on API error and compaction cards now display in local time.
- Undo and Redo in a native tab now also keep a file that you save while they run or right after the agent wrote it, one that Redo cannot read, and one that you changed between two edits of a turn when a later undo became final and the chat was opened again. Before, these changes of yours could be lost. On Windows and macOS a file the agent named in two spellings can be undone after a restart, also in existing chats. A link that leads to another folder than before, also one changed while they run, no longer makes them change the wrong file, a file you replaced with a link is kept, and a Redo that could not read or replace a file, or whose drive is offline, can be tried again. When the end of an undo cannot be saved, the tab says so and Switch tries again.
- Write and Edit in native tabs no longer replace a file you save, or replace with a link, while they write it or right after. The agent is told that the file changed and must read it again. Write refuses a named pipe or device instead of waiting for it.
- Stop in a native tab with commands in the background ends the turn at once, also while the disk is slow.
- Settings › Remote can show your native tabs on your phone, read-only, through your own Cloudflare Access sign-in: the open tabs, and each chat live with its earlier messages. It is off by default, listens only on this PC, and answers only the email addresses you name there. Setup: [docs/REMOTE.md](docs/REMOTE.md).
- A native tab no longer starts an automatic summary on the size its chat had before the turn that just ended.
- On Windows, a removed ChatGPT sign-in that Credential Manager shows again right afterwards is removed again, as API keys already were.
- Saving or refreshing a ChatGPT sign-in in one Switch process and changing a key in another now take turns. Windows could show the older state of its key store for up to about a tenth of a second meanwhile, and a request made just then went out without its key or with the one before; on Linux one process could undo the other's change, and on macOS two could mix up the pieces of a sign-in.
- On Windows, a removed API key that Credential Manager shows again right afterwards is removed again, and is not used until that succeeds. A key whose removal failed keeps its Remove button, and saving or removing a key waits for another window that is doing the same instead of failing.
- On macOS, a background command of a native tab that ends just as you stop it or close its tab is no longer recorded as failed with "Operation not permitted".
- The Workers tab shows what a job itself used, its sub-agents included, beside its whole session and its branch: fresh input, cached input, output and reasoning. A job that goes on in an old session no longer looks as large as that session. What is missing from the numbers is said under them, and so is a damaged file Switch cannot keep them in.
- When a worker session has grown large, the Workers tab says so before you use it again, and copies a request to continue or a short brief for a fresh session.
- The Workers tab keeps the findings of a change's reviews as one list: what is open, what was fixed or withdrawn and what the reviewer said, and which commit was reviewed. It copies a brief for a full review and one for checking the fixes, and says when two checks in a row left a finding open. An empty list is never shown as leave to merge.
- Settings › Workers suggests a worker and an effort for the next job and shows how much of its plan's week is used, for Claude accounts, Codex and Antigravity. It is a suggestion only: nothing is started or switched.
- "Open as…" with an account you pick no longer asks whether to copy a session of another account. The copy starts at once, and a note offers Undo for 15 seconds. Undo leaves a copy with new or changed messages or files alone. Where you did not name the account, Switch still asks.
- When a tab's account is out of usage, an automatic handover no longer tries and fails there. The handover dialog opens with another account chosen that has usage left, and that account writes the summary. With no such account the handover waits for the reset. An account at its limit that has paid extra usage left goes on as before, unless Claude refuses it.
- Switch never picks an account by itself that has only paid extra usage left, for a handover or for the summary of a native tab. You can still choose one: its row in the handover dialog says "uses paid extra usage". When no account has included usage left, none is chosen and the dialog says so.
- "Open a copy" with the option to delete the original now keeps the original unless the copy holds the whole conversation and its saved files. Differences that Claude Code itself makes in every copy no longer count, neither there nor for Undo of "Open as…".
- The native agent can set a subagent's effort (`effort` in the Task tool), one of the levels its model lists. Left out, the subagent uses its agent file's effort or the tab's, as before.
- A subagent on a model whose context window is not known is refused at once when the instructions and tools alone are too large for the 64,000 tokens assumed. It used to fail after two summaries. A native tab on such a model shows a note instead. Both say where to set the window.
- A model whose name ends in an effort (`-low`, `-medium`, `-high`, `-xhigh`) and has no context window of its own uses the window of the model without it, in native tabs, subagents and headless jobs. Settings › Native agent shows which window holds, and where none is known.
- Native tabs keep each endpoint's model list current: it is read again when Switch starts, and when the model menu opens and the list is over ten minutes old. Context windows you typed stay, also for a model the list leaves out for a while. When a read fails or gives no models, the saved list stays and the menu says so. A changed context window also reaches open tabs of another Claude Switch window, subagents started while the tab is busy, and a subagent that is resumed. A conversation on a model that is no longer listed goes on, marked "(not listed)". A key from an environment variable is not sent by itself to an address you changed, or for a variable you just named, until you use Read models or Test there.
- A native chat that turns out to be too long for its model while the gateway is already answering is summarized and goes on. Before, the turn ended with a general error.
- GPT models of a ChatGPT sign-in have effort levels in native tabs. Press "Read models" once in Settings › Native agent to get them.
- When the gateway is busy, with too many runs at once or with an earlier request of the same chat, native tabs, their subagents and the summaries in the middle of a turn wait and try again by themselves for up to ten minutes, and say so under the message box. Before, the turn ended after a few seconds with "This account is out of usage for now." Stop ends the wait. That notice also goes away once the model answers again.
- A request a service refuses for good (`x-should-retry: false`) is no longer sent three more times. The error shows at once.
- After Stop during a tool call, a native chat goes on when you change the model or the API format, and a side question or a fork works while the original's call still runs. Before, the gateway could refuse them with a 409 for up to half an hour, because the history held a call it still waited for.
- A message sent while a native tab's own model writes a summary ends that summary first, so the two no longer meet at the gateway.
- On a Claude Code form shown only in the terminal, Chat now submits an answer you type on the last row of a page.
- When auto mode blocked a call and Claude Code asks "Run anyway?", Chat shows a card with the choices Claude Code offers (once, this session or always, deny) and the tab is marked as needing you. A prompt Chat cannot read for certain is answered in the terminal.
- Chat folds a Code Mode script into one row and shows each call it made with its edits. Waiting for the script no longer looks like waiting for you. Resuming, copying or handing over the session keeps it in Code Mode. Switch explains why the desktop app cannot open it.
- Further accounts also share the `rules` folder, and Accounts warns when an account no longer gets the first account's instructions.
- `/changelog` is in Chat's command list and opens in the terminal with the keyboard in it, as `/workflows` now does.
- Before Chat says that Claude Code may be waiting for you, it asks Claude Code itself. If Claude Code reports it is busy, Chat holds back the card. If it says why it is waiting, Chat can show the reason.
- A failed or stopped workflow has **Resume in /workflows** in Chat's side panel.
- Settings › Claude Code › Advanced has **Show previews in local notifications**, and it is synced between accounts.
- A long native chat or subagent on a Claude model of the gateway no longer ends with "Two summaries in a row left more than three quarters of the compaction point in use" although its own request is small. After a summary in the middle of a turn the gateway begins a new process instead of going on with the old conversation, a history the gateway's Claude Code shortened on its own is summarized before it can come back whole, and usage added up over several calls no longer sets off a summary.
- Native tabs have one permission mode each, in the tab's menu: Ask, Edits, Open and Sandbox. **Open is the new default**: commands, file changes, web requests and MCP tools run without asking, in any folder and without a sandbox, deletes and force pushes included. File tools still ask for `.env` files and credential folders. Existing native tabs move to Open, which the window says once; pick Ask or Edits in the tab's menu to be asked again. Subagents, worktree tabs and forks inherit the mode, and a change holds for the running turn. The headless agent is unchanged.
- In native tabs, a permission nobody answers for five minutes is declined and a question is left to the agent, so a turn no longer waits for hours. The agent is told that nobody answered, and to skip what needs permission. Typing or picking in a card starts the time again; cards that come back after a restart wait until their tab is shown.
- Several busy native tabs with MCP servers no longer freeze each other: idle servers used up the threads that reading, editing and searching need.
- Native commands no longer wait for the shared output cache to be counted, and a command that succeeded is no longer reported as failed because its output came late or it left a process running. Long results of subagents and MCP tools are kept while the cache is busy.
- An internal error in a native turn, tool, command or subagent now ends that work with a message instead of leaving the chat running for ever.
- Approval choices in native tabs say what they cover. Allowing one `git push` no longer covers later ones, and saved rules for it ask again. Session approvals survive a model switch.
- Cards of native subagents offer the same choices as the chat's own. What you allow for this session holds for the chat and all its subagents, and other waiting cards it covers settle by themselves.
- One approval can cover edits in a whole git worktree or repository. `.git`, `.claude`, `.env` and other protected or private files in it still ask.
- Approving a script such as `cd <folder>; git add …; git commit …` lists the start of each command and later covers scripts made only of those. Changing into the chat's folder or an approved worktree, or `git -C` into it, needs no approval of its own. A script that goes to any other folder is approved as a whole.
- Deletions, pushes in every form, and commands that run a program named in an argument (`git rebase --exec`, `git submodule foreach`) are approved as the exact command only. Saved rules for `rm` and `Remove-Item` are switched off, which Switch says once. On Linux and macOS a saved command rule no longer lets the command out of the sandbox; "always run outside the sandbox" does that.
- Stop in a native tab works at once while Windows is still starting a command, and that command does not run. A command or MCP server whose process never gets started now ends at its time limit. On Windows other starts may still have to wait for it, as the system may start processes one after another.
- Grep and Glob in native tabs stop after two minutes and give what they found, marked as incomplete.
- When a service does not answer for two minutes or more, the native tab says so with the minutes, also for a subagent.
- A network folder that does not answer no longer holds up other native chats: the call that needs it ends after two minutes.
- After an internal error the chat names the place in Switch's code, and a message waiting for the next turn comes back.
- "Default" effort in native tabs is the provider's own default and no longer follows Claude Code's `effortLevel` setting.
- A key in a saved goal is hidden even when the first attempt to save fails.
- Native auto mode adds structured, platform-accurate sandbox refusal reporting (shared across foreground, background, timeout hand-over, and preparation errors without letting untrusted command output recommend widening permissions), extra user-chosen writable build-cache folders in Settings › Native agent, separate "always run outside the sandbox" prefix rules created only from refusal cards (never for shells or interpreters), Switch worktree support under `.claude/worktrees/`, non-blocking bounded process-tree shutdown, and resetting network access when auto mode is switched off. Windows auto mode remains off pending disposable-VM verification.
- In native tabs, "Allow all tools in this folder without asking" (and the shell-only grant) now runs scripts with redirections, variables, substitutions, loops, heredocs, and here-strings without asking, while still asking — and showing a one-line reason on the permission card — for dangerous commands (including nested ones), private locations (`~/.ssh`, `~/.aws`, `~/.gnupg`, browser profiles, Switch settings), protected files or writes/redirections outside the folder, reading `.env` files (not `.env.example`), and unanalyzable scripts (`eval`, `iex`, variable command names, malformed syntax). The switch text states plainly that commands run with your rights and without a sandbox, and that command-text checks are a help, not a wall.
- Native agent sessions now appear alongside Claude Code sessions across the Sessions list, details pane, filters (All, Running, Waiting, Pinned, Unseen, Hidden, Archived), grouping, conversation search, Quick Switcher, and command palette, independently of the OpenCode toggle. They support pinning, hiding with undo, archiving, multi-select archive, and lock-safe deletion to the Recycle Bin.
- Native tabs now have matching right-click menus (including Hand over as…, Hand over at…, Continue in another folder… reopening in-place as a native tab, Open working folder, Find…, Goal controls, persistent Rename tab…, Close, and Close others), goal rings on the tab strip, and native agent wording instead of leftover OpenCode text.
- Native sessions (open or closed, from the row menu, tab menu, or details pane) can hand over to Claude Code CLI (with account choice), Claude Desktop (copied to clipboard), Codex CLI, ChatGPT app, OpenCode, or another native endpoint and model, with confirmed lock-safe original deletion. Clicking "Open in… ▾" now only opens the destination menu instead of starting a native tab immediately.
- Native agent tabs, list rows, details headers, and Quick Switcher hits now display the pixel-exact Scout icon (16/24/32 px per DPI in light and dark themes, with an 8-frame 1.5 s working loop that repaints only the icon square while visible and a static reduced frame when Animations are off).
- Native tabs apply new folder permissions to matching calls already waiting for approval. On Windows, a literal Git merge revision starting with a digit can now match a saved rule.

- On Windows, a successful key save refreshes open native tabs even if Credential Manager cannot immediately read the new key. Search keys follow the same save rule.

- Automatic native handovers build and keep the verified client for the first turn and wait for review if the destination changed or the key remains unavailable. After a refusal, the next prompt or retry reads the saved key again.

- Native summaries keep newer findings when space runs out. Handovers keep pasted headings intact and point to the earlier session for archived findings.

- Native summaries recheck the destination before each request and keep worker notices out of your instructions. Sending a held handover keeps stopped background work paused.
- Native compaction gives the session’s own model file paths, arguments and findings even when it worked silently. Outside writers keep their existing consent limits. If a second request still returns no useful facts, a muted line marks the thin summary and the work continues.
- Native tabs and headless jobs can compact during a long request and carry on without another prompt. The model keeps recent messages and tool results and can look up earlier work with SessionHistory. The tab's own model normally writes one summary using the existing request prefix and carries exact findings forward. Long tool results are split if needed so their middles survive. Outside writers can prepare summaries in the background. Undo works across summaries. The default limit is 1,000 ordinary calls, including rejected requests. Two summaries in a row that leave more than three quarters of the compaction point in use stop the turn and show what takes space.
- Native sessions keep earlier instructions, rejection reasons and tool screenshots across compaction, including embedded MCP images. Undo no longer copies the conversation. Older Switch versions may show undone turns if you reopen the session there. The context panel includes reported summary writer usage.
- Background notices leave unread output available after archive gaps and shortened reads. Automatic wakes retry a missing key once.
- Changing a connection or key protects pending output and notices without rebuilding command archives.
- Command output hides keys even across page and file boundaries. A possible key prefix waits for more output or the end of the command.
- A fork announces its own commands even when their IDs appeared in the original conversation.
- Headless jobs keep reasoning separate for saved endpoints sharing an address.
- Finished command previews survive repeated closes and handovers. After a restart, Switch uses the saved redacted preview when the original log's keys are unavailable.
- The last output of a command is kept when its log could not be saved and the final preview is shorter than the earlier one.
- A command that ends just as its tab closes keeps its ending and its last output.
- A handover hides the new endpoint's key in the command output it takes over.

- Native Bash approvals retain tighter sandbox settings and ask again when the card changes. Commands still run with a bounded preview if the private output cache is unavailable. Read can extract PDF pages on macOS.
- Native tabs keep background results through model changes, undo, compaction and handover. A handover carries pending worker waits and leaves stopped results waiting for your next message. The ledger keeps redacted previews of unread command output if the original log is gone.
- An undo confirmed with a message that has a picture is made final with that message once the model's capability is known, instead of leaving the message held.
- A fork takes over the conversation as it was, not the background work: it is not told that the original tab's work was lost, and that work goes on in the original tab.
- A handover keeps every key the earlier session used out of the new one: of its file, and of what it is told and reads back, for work that had ended and for work that was still running.
- No client follows a redirect to another address: the Responses transport of an API-key endpoint and the sign-in's token requests, as every other client before. Under the cache trial's request guard no redirect is followed and no request is sent again on its own.
- Signed and encrypted reasoning stays with the connection it came from. Every provider and every saved endpoint has an identity of its provider, its endpoint name and its address, never of its key: switching between two connections under one address, or between two addresses of one provider, sends nothing of the first's reasoning to the second, and coming back replays its own. A session saved before goes on without that reasoning.
- Native tabs recover queued prompts after quitting or a crash and skip prompts already recorded in the session.

- Native chats can switch models, compact and hand over after recovering a partial history write.
- Native sends ask before committing a staged undo. Recovered drafts stay in the message box or in a separate draft row until you send them.
- A native goal that is set or resumed after Stop no longer brings back the results Stop held back: they wait for your next message. A subagent that finishes before its answer could be saved keeps it. Another program's rewrite of a session file is still found after Switch writes to it, and a file that only changed its time no longer pauses a goal or cancels a continuation. With few model calls left, a goal's review goes before the tab's title.
- Native goals can resume after Stop with the calls left in the tab. At the limit, choose whether to start a fresh budget. Subagents leave the last 20 calls for the parent, and the estimated cost includes goal reviews.
- If a scheduled continuation is more than 30 minutes late, the native tab waits for you to choose Try again.

- Stop in a native tab pauses its goal and cancels planned continuations. Background results wait for your next message. Goal rounds, reviews and subagents share the tab’s call limit. Reset times show the local date when needed.

- When a native account reaches its usage limit, choose Try again or schedule one continuation for the reported reset time. A restored tab keeps that choice only on the same account.

- Set a goal from a native tab’s menu. A separate reviewer checks each result and the tab continues until the goal is met, blocked, paused or at its limit.

- Native tabs can continue a subagent with its earlier conversation and run it in the background. Stop also stops subagents.
- Native handovers keep the worker bridge alive for pending jobs. Retrying a held summary respects Stop, also when it is sent after a restart from the save made before it left.
- A native handover starts an MCP server anew when the old one crashed, instead of sharing its dead connection.
- Closing a native tab no longer leaves an MCP server that stopped reading running for ever.
- After a handover replaced an MCP server under its name, the same call is made to the new one instead of being refused as already running.

- Native tabs keep background results through model changes, undo, compaction and handover. Long reports stay readable after reopening. A handover carries pending worker waits and leaves stopped results waiting for your next message.
- Restoring a native session from two windows keeps both drafts and all held prompts. Native actions ask for confirmation again if taking over reveals changed history or a changed undo.
- Native tabs signed in with ChatGPT send stable cache routing with their Responses requests. The sign-in check reports input and cached tokens across tool steps, later turns and a reopened session, and attempts sign-out on interruption.
- API-key Responses sessions identify the endpoint independently of the key. If the endpoint rejects saved encrypted reasoning, Switch retries once without it and omits it for the rest of the session.

- Native tabs keep held prompts through model changes and restart, and ask you to review changes from another window before sending.
- Side questions use the tab’s model settings, show their token counts, and add their cost to the tab’s total.
- Native pane fixes keep covered permission cards out of reach, wait for `@` file matches, reject stale diff comments, and keep forked permissions and live jobs separate. Side answers use the active context and survive model changes. New worktrees show how to initialize submodules.
- A native tab can open another tab in a new Git worktree, starting from the current commit with a suggested name.
- Right-click a sent prompt in a native chat to fork its earlier conversation into a new tab with the prompt ready to edit.
- A fork is not opened on an endpoint that was replaced while its conversation was copied; the window says so, and the fork stays saved.
- Select lines in a native tab’s Files diff and add comments as quotes in the draft. Several comments can be collected before sending.
- Use `/btw` in a native tab to ask a side question while the main conversation runs. The reply opens in a temporary card.
- Type `@` in a native tab’s message box to find files and folders in its working folder. The picker skips ignored paths.
- The Agents and Shells panels in native and OpenCode chats show running entries first, newest first. Worker jobs and subagents share one list, and new entries above the visible cards keep the reader’s place.
- Native tabs: text a turn streamed and then ended without saving leaves the screen with the turn, instead of staying until the next message. When the turn failed before saving its answer, the text stays on screen and the notice says it was not saved, so nothing the model wrote goes without a word.

- Native tabs: while an answer streams, the tab changes only the new text instead of copying its whole conversation for every piece the model sends, so a long session no longer keeps the window busy while the model writes.

- A native session has one writer across windows and headless jobs. A second tab can read it and continue when the first closes.
- A native tab reopened with a waiting approval or question shows it even if you pick another model while the tab opens. The choice takes effect after the turn settles.
- Native tabs keep a model choice made while the session opens and apply it when ready, including after **Try again**.
- A model picked while a native tab opens is used for its handover's first message. The tab keeps its instruction notices and finishes saving any staged message before changing models.
- A path that does not answer in time is not asked again while a native tab opens: the project's instructions are still read, on their own time, when the place of the global file is slow or offline. It could cost them their time too, and the tab could wait for good.
- A native tab says again when an instruction file that was read well is missing or cannot be read at a later opening. That was said once for ever.
- **Try again** in a native tab takes the session at once when it opened before the pane looked. The tab could stay at Connecting until something else woke it.
- Instruction notices and `/mcp` results in a native tab stay where they came in the conversation: new messages come after them. They stayed below the newest message for ever.
- A native tab whose session could not be opened says what went wrong, with Try again. It showed the words for an unsupported OpenCode version and a button to open a terminal.
- Headless jobs say on stderr what was cut or left out of their instructions. The events on stdout are as before.
- Native tabs read the global instructions and the project's instructions each within three seconds. A slow project folder no longer takes the global ones down: a part that takes too long is left out on its own and said so. A file that was left out, then sent, then left out again is said again.
- Native tabs keep their starting instructions when changing effort or allowing an MCP server. Tabs open in the background, report unavailable instruction files, and show every instruction notice and /mcp entry in the chat. Headless jobs use the same instructions and skills.

- Native tabs read **global instructions**: your rules for every project, from Switch's own `AGENTS.md` in its settings folder, or from `~/.claude/CLAUDE.md` while there is none, so they apply from the start and need no Claude. Settings › Native agent shows which file is in use, makes Switch's own (empty or as a copy of Claude's) or opens it, and takes another file or none. The project's instructions win where they disagree.
- Native tabs also read skills from Switch's own folder (Settings › Native agent › Skills) and from a project's `.agents/skills`. On equal names a project's comes first, and Switch's own before Claude's.
- Project instructions in native tabs go up to 64 KiB (it was 32). The tab now says when a file was cut or left out, and once per session when one is over 16 KiB; the agent is asked to keep such files short and to suggest shortening them, never to cut them unasked.
- Switch's settings folder is shown in Settings, opened from there and given to native tabs as a normal path on Windows. It was shown with Windows' `\\?\` long-path form, which "Open" may fail on and `git` and `cmd` refuse.
- A long instruction file that native tabs cut at the limit no longer ends in a broken character.
- Native tabs do not send a project file that is a link to a file outside the project or to a private file (an `AGENTS.md`, a `CLAUDE.md` or a `SKILL.md`), and the Skill tool gives an error instead of returning one; the tab says so. A folder you did not trust could otherwise have a key file sent to the model. The files you chose in Settings may still be links.
- Settings › Native agent › Open for Switch's skills folder works on Linux and macOS; it failed every time there. The folder is made readable by you alone, as the settings folder is.
- Settings › Native agent looks at, makes and opens its files in the background, so a path on a slow or offline share no longer freezes the page, which shows what it last found meanwhile.
- Native tabs save any waiting tool results before compaction, handover, model changes, or closing.

- Bash approvals keep their sandbox and network restrictions if auto mode changes before the command runs.

- Native permission prompts and end-of-turn notifications now reflect the settled session state. Viewing a running subagent no longer stops it.

- Native Undo and Redo include subagents’ file edits. A session file has one writer, and switching models transfers that writer to the new session.
- Native Write preserves UTF-8 BOMs and CRLF, and ChatGPT sign-out reports a failed remote revocation.

- When native auto mode needs approval for a Bash command, you can allow it once, allow that exact command for the open session, save an eligible rule, or reject it.

- A dropped MCP server reconnects on the next native tool call if its working folder still exists. A call interrupted by the disconnect is never replayed.

- Native Read and conversation history allow pictures for unknown model aliases on custom endpoints. Catalogue providers require confirmed support, and text-only models see a picture omission marker. Read also extracts text by PDF page range.

- Native Bash runs commands without interactive input, with pagers, editors and Git credential prompts disabled in foreground and background work. It preserves configured Git SSH transports.

- Linux auto mode allows package managers to set file permissions.
- Native Read limits the memory and time available to the PDF reader.
- Native undo keeps files with intervening changes between tool edits in the same turn.
- Native Bash keeps session-private output logs for seven days after each command finishes, with per-command and folder size limits and a free-space cutoff. Long results show both ends and a path you can open with Read.

- The native agent keeps completed tool results in the conversation if a save fails, and retries the save before accepting more work.

- The headless native agent keeps prompt acknowledgements and turn results in order when a save fails or a job is stopped. It reports unsupported pictures before sending a request and keeps the final result after its background shell status.
- The headless binary reads a saved endpoint's key for its own address, as the window does, and refuses one saved for another address without sending anything. Its commands and MCP servers start without every provider's key variable, and a subagent runs in its model's saved context window.
- A native session opened again on another day or git branch no longer loses the provider's prompt cache: the date and branch moved out of the system prompt into a note after your message, sent again only when they change. MCP tools are sent in order of name, whatever order their servers start in.
- A native tab's context size no longer drops to zero, or jumps to the whole turn's sum, with gateway models that count tokens only at the end of a turn. Cached tokens that an endpoint does not report are no longer saved as zero.
- After an undo, a native tab's context size is measured again instead of staying at the size before the undo, and its token breakdown shows one call's figures rather than a whole turn's beside them. Pricing the average call can give a high or low estimate when the calls fell into different tiers.
- A native session reopened while a call waits for approval still shares a turn's summed token count over its calls, including those before a steering message and those saved with all-zero usage by older versions.
- An MCP server's instructions are no longer lost when the first of its tools is held back by a subagent's tool list or the headless binary's exclusions. A tool schema's keys are sent in one order whatever order the server lists them, so the provider's cache holds after the session is reopened.
- The date and the git branch are told to the model again when they change during a running turn and a message goes in mid-turn, not only with the next message.
- The cache trial (`cache_trial`) budgets 600,000 input tokens across at most nine requests, retries included, and stops if the endpoint omits input usage. It offers read-only tools and refuses every tool call before it runs.
- The cache trial's request limits are asked before every request, on a provider of the list as on an endpoint of your own.

- Native agent sends pictures to custom gateway model names once the capability lookup finishes.

- Native agent keeps a new provider when its first key save is interrupted, uses replacement keys in open tabs, and reads reported context windows with the model list. Sends with pictures wait briefly for the model capability lookup.

- Native agent saves API keys for their current origin and asks for them again when it changes. Settings finishes queued key changes at exit or retries interrupted deletions at the next start. Model refresh checks named models first and keeps earlier context windows when discovery falls back.
- A native tab keeps the key of the endpoint it opened on, and reads it again for each of its requests: its turns, side questions, subagents, titles and summaries. Moved to another endpoint, it reads that one's key from then on; the key of the endpoint before is never sent to the new address. An endpoint replaced or moved in Settings leaves its open tabs as they were: nothing is sent, and the tab says its endpoint changed.
- Settings › Native agent: **Add a provider** is a list to search, with every model provider that oi-kit brings: about 60 presets such as DeepSeek, Groq, Mistral, Moonshot, Z.AI, Fireworks, Together, OpenCode Zen, LM Studio and llama-swap, plus OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama, Azure AI Foundry, Databricks and Snowflake. Each asks only for its key (with a link to the page that gives one) or its address, and shows the host the key goes to. **Custom endpoint** and the ChatGPT sign-in work as before. The endpoints are kept apart in the settings file, so an older Switch leaves them alone. None of these providers has been run against the real service yet.
- Native agent: a picture pasted into a chat on an OpenAI-compatible or Responses endpoint reaches the model. It was replaced by a line saying the image was omitted, on every model. Models known to take no pictures still get that line.
- Native agent: **Read models** refreshes context windows from the provider and keeps manual limits. Picture attachments are sent as image parts, and paths typed in a prompt stay text. Settings checks and saves provider keys in the background.

- **A native tab wakes its agent when background work ends.** A command started in the background or moved there at its time limit, a long call of an MCP server, and the jobs claude-workers' bridge starts tell the agent when they end, with their output: between two steps of a running turn, or by starting a turn in an idle tab (a small "Task notification" line says why). Each end is told once, also through a compaction, an undo, a model pick or a restart; the news does not start a turn's budget of model calls over, and a turn that only news started stops after 40 model calls and says so. `BashOutput` reads a long report part by part.

- Switch keeps originals when a handover's first message has no finished answer, when work continues after a skill handover, or when an account copy no longer proves the current original.

- A rewind or a new attachment with conversation content makes an earlier handover summary stale and keeps the original session. Switch also keeps the original when it sees an attachment type it does not recognize.

- Sessions written by newer Claude Code versions (2.1.340 and later) are handled as before again: their new bookkeeping records no longer make a finished handover summary count as out of date, keep a handed-over original from being cleaned up, hide a session from **Clean up duplicates…** or leave an account copy unverified. A tool call that began and never finished still counts as a change.

- Native compaction asks you to reopen a session that continued in another window before it writes
  a summary. Late titles can still arrive, and a typed context window takes effect after a short pause.
- Native agent compaction refuses a stale session file, waits for staged undo, and retries failed
  automatic summaries with increasing pauses. A saved summary clears the full-context warning and
  keeps any open subagent transcript in view. Open tabs check the gateway address and format before
  using its wait or model, and Settings refreshes endpoint rows when another window changes them.
- Every key a native session used stays out of its file and of what it shows: a replaced key together with the one before it, from the moment the first request could carry it, also in a tab opened while its key was still being saved.

- Native agent tabs: an automatic summary is always a **compaction in the same session**, whatever Settings › Handovers says under "Where it continues" (that setting is for Claude tabs, and its help lines say so now). It is quiet: no toast, and nothing in the chat but the muted "Context compacted" line with the summary folded away. The messages, the scroll place and unsent text stay as they are; a message sent while the summary is written is kept, and the summary is written again once the tab is idle; a failure is still said. "Hand over to a new session" stays in the tab's menu.
- Settings › Native agent: **Wait for a cold cache** is each endpoint's own (under the endpoint, beside its key) instead of one value for all of them. On "Default" it follows the endpoint's format: 55 minutes for Anthropic, 28 for OpenAI-compatible and 30 for OpenAI Responses. They are estimates set just before the gateway lets an idle conversation go (claude-workers 0.8.1: 59 minutes for Claude, 30 for Codex). A native tab uses the wait of the endpoint it is on, also after its model is switched to another endpoint; the tab keeps its token count and idle time over the switch, so a compaction that was waiting is not lost. GPT through the gateway (Codex) now lands an early compaction too; a Responses endpoint with an API key never does and has no wait row. A wait changed in Settings, or brought in by another window's save, is judged at once for open tabs. A single `coldMinutes` saved by an earlier Switch is taken over by every endpoint without a value of its own and leaves the file at the first save; a saved value that is not among the choices is shown as it is, not as another choice.

- The ChatGPT sign-in check tries to sign out on interruption, budgets every inference attempt and shows the cached share of each request.

- ChatGPT sign-in sends the native agent's system prompt in a form eligible for caching, with a fallback for models that refuse it.
- The native agent's ChatGPT sign-in check compares prompt caching at three sizes and reports the result after sign-out.

- Pictures in an unsent message of a native tab are kept across a restart. They were lost before.
- One missing or damaged saved picture no longer keeps every tab from being offered at start. The tabs come back with their text, and Switch says that a picture is missing. A waiting message whose picture is gone says so and is not sent without it: take it back and add the picture again. In a native tab it does not hold up a model change, other messages or a goal, and Undo after Take back also removes the mark of the missing picture, or a picture that had no text with it.
- In a native tab, messages and goals sent after a message with a picture wait while Switch checks whether the model can take pictures. They could go first before.
- In a native tab, Stop ends everything that would be sent by itself: messages that wait for a picture check, a model change or their own saving stay, held, until you send them. "Stop and send now" sends its messages in the order you sent them and holds the later ones. A message that goes by itself says what it waits for and offers no Send now. Picking another model holds what waits for the picture check at once, also when you pick the first one again right away, and such a message no longer passes those a failed turn gave back.
- In a native tab, "Hand over to a new session" waits until the messages you sent before it have gone in. A message behind a goal could stay behind before. While the summary is written the tab says so, counts as working and offers **Cancel**, which also ends the running request.
- In a native tab, a handover and a model or effort change that waits no longer overlap: the one asked for second is refused and says why, and the `/model` or `/effort` line stays in the box. The Handover button and "Hand over as…" follow the same rule. Together, a message could reach the new session without the handover's summary. A missing picture in the box no longer holds the summary back, and messages and a goal sent behind a summary that could not go in wait for you, also those for a model you picked meanwhile.
- A handover overtaken by a message while its summary was written says that it was given up and has to be asked for again.
- A handover written from the dialog stays usable after you change only the model, and is refused as outdated once a message followed. It could be the other way round before.
- In a native tab, a message you take back is no longer sent while the tab is being saved, "Send again" waits until the message before it is saved, and a message for a model change you cancelled does not go to the model you stayed on.
- In a native tab, a draft that waits above an empty message box is kept, with its pictures, when you change the model, effort, folder or project MCP servers. It was lost before.
- In a native tab, a message stopped before it reached the conversation comes back to you. One stopped before an answer stays in the conversation, and the tab says so.
- A native tab shows as working while it writes a summary or checks a goal.
- In a native tab, Stop is there while a queued message has its turn. The tab said it was idle before.
- Switching tabs with the keyboard while the mouse button is down lets go of a divider, a text selection or a button of Sessions or Workers, so it no longer follows the mouse later. This includes the switch between Sessions and Workers. A press on a button of the chat, such as an approval, no longer acts when you come back and let go.
- In JSON mode, text typed for a question Claude withdrew is no longer in the next question's field.
- Text typed for a question or permission card of a Claude chat goes when another call takes the card's place, so it is not sent as the answer to that one.
- Holding Enter on a question card's "Open terminal" no longer answers the question in the terminal, and Space there no longer types a space into it.
- Text typed for a question read from the terminal stays only for that same question, with the same choices. Another one in the same words starts with an empty field.
- The menu of a question card's answer field gives that field the keyboard, also from the search bar or after Claude took the terminal drawer from a shell.
- The Files and Outputs lists beside a Claude chat show local times. They showed UTC.
- Dates of old sessions, shells and tasks use the clock of that day. They were an hour off after a daylight saving change.
- On Linux and macOS, times in chats, usage limit resets and goals follow the computer's time zone. They were UTC, and "resets 3pm" in a limit notice was read as UTC too. A changed time zone counts at once.

## 0.1.29 (2026-12-18)

- With Claude Workers in CLI mode, the Claude Code update check now also checks the Workers bridge copy OpenCode runs (`bridge\opencode-v1\workers-bridge.exe`, registered as `cliworkers` in OpenCode's config): it must carry the reader checked with the new version, as the Claude bridges must, or the update waits and the notice names it. Not registered, or Print JSON mode, is not checked.
- With Claude Code 2.1.352, Chat's card for the calls auto mode blocked shows a blocked Bash call as its command again (`mkdir …`). That version shows the code the model wrote for the call (`const r = await tools.Bash({command: …, description: …}); r`); the card reads it as the command only when it is exactly one Bash call with a plain command and a description, and shows any other code, such as another tool, as Claude Code draws it.
- The tab's Hand over at… menu explains each **Where it continues** choice on hover: what writes the summary, where the conversation goes on and what it costs once the prompt cache has expired. "This tab, same session" says it is Claude Code's own `/compact`; in a JSON tab its greyed-out row says why it is off, and "Use Settings › Handovers" names the choice it follows.

## 0.1.28 (2026-12-18)

- **Compact in place ("This tab, same session").** Settings › Handovers and the per-tab Hand over at… menu now offer **This tab, same session**, which runs `/compact` through the slash-command gate without starting a new session so Chrome tab groups and background jobs stay attached; token handover steps extend to 1M with model-specific per-tab hints, and **Claude Code's own compaction** reflects the account's `autoCompactEnabled` setting.
- **Tab marks keep turning while background work runs.** After a turn ends, a Claude tab's star keeps turning, slower and with a smaller pulse, while its background shells, monitors, subagents or MCP tasks still run, and stops when they end; an OpenCode chat's ball stays lit, dimmer, while a shell or script runs on. The tooltip says "Background work runs".
- **Worker jobs in the OpenCode chat.** A job an OpenCode chat hands to a worker (`cliworkers`, from a script or directly) now shows in the side panel's Agents tab with its state, worker, label and effort, counts in the working line while it runs, and opens in the Workers tab on a click. The Workers tab also lists jobs from every bridge state folder the OpenCode and Claude Code MCP settings name (`WORKERS_STATE_DIR`), not only `%TEMP%\claude-workers`.
- **Quote reply.** Select text in a chat message, right-click and choose Quote reply: the text goes into the message box as a quote (each line starting with `>`), with the cursor ready below it. A draft you already started is kept, and Ctrl+Z takes the quote back. Works in Claude tabs' Chat and the OpenCode chat.
- **Unread since.** Coming back to a chat tab, a Claude tab's Chat or an OpenCode chat, that got new messages while you were in another tab, a line such as "Unread since 20:41" marks where the new ones start, and the tab opens at it if you had been at the end. If you had scrolled up to read, you keep your place. The line goes when you leave the tab.
- **Stop and send now in the OpenCode chat.** A message waiting during a turn now has a "Stop and send now" button: it cuts off OpenCode's current step, as Stop does, and the waiting messages go in at once as the next turn, each once. OpenCode cannot hand a message to a step that is still running as Claude Code's Send now does, so the button says it stops. It is greyed out while nothing runs or while a permission, question or Take back is still open, Tab reaches it, and its tooltip says what it does or why it waits.
- **A message of only "3." (or "-", "#", ">") shows whole.** It was drawn as an empty Markdown list item, heading or quote in a bubble as wide as the conversation and too short for its line, so the "3" lost its bottom and looked like another script's letter; such a message is now shown as typed, and an answer that ends in an empty list item ("2." while it streams) keeps its last number whole.
- **OpenCode's background server stops with Switch when Switch started it.** A server started with **Start server** is stopped when you close the last Switch window, unless a turn, a retry or a background shell still runs on it, or it was restarted or replaced meanwhile. A server Switch only connected to is never stopped, and neither an update restart nor closing a second window stops anything. Closing waits at most five seconds for it, after the window has gone.
- Answers and messages are drawn with the same text renderer as the rest of the window: on Windows through DirectWrite, with glyphs fitted to the pixel grid vertically and slanted italics in fonts that have no italic. Text in the chat may look slightly different.
- On Windows, the title bar keeps Switch's light or dark look after any Windows settings change; it went back to the system's mode.
- On Linux under X11, the first window opens at its full size (it opened 72 px smaller each way), and a tray icon goes away at once when Switch closes. From the newer shared toolkit.
- A picture pasted into a second window that crashed before it first saved its tabs no longer stays on disk for good: the next start removes it, and never a picture a running window still uses.
- A subagent waiting for the model to answer no longer shows "Unknown" after two quiet minutes: it shows Running while its Claude Code runs. The Agents list in Session view (Chat off) now also reads the terminal's agent list, as Chat does.
- Tab marks: Claude's star stays in the middle of its tab mark while it turns (it moved up and down by a pixel or two), and an idle OpenCode tab shows the working disco ball still and unlit instead of OpenCode's logo, at the same size and place. At 131% display scaling a working mark no longer shifts by a pixel and leaves a line behind.
- The OpenCode chat no longer shows Magic Context's `§N§` tags in answers and reasoning, also in tables and while an answer is still arriving. Tags in code stay, and Copy gives what you see.
- A message waiting when you press Stop in the OpenCode chat no longer claims it "goes in after the current step": OpenCode keeps it but does not send it by itself. Its row now says it was not sent and offers Send now beside Take back; otherwise it goes in, first, with your next message.
- When Claude Workers runs Claude Code interactively (`claudeMode: "cli"`), a Claude Code update or put-back from Switch now waits until that version has passed the Workers check and every registered bridge carries the tested reader; otherwise it says why: no Workers result for that version yet, no registered bridge, or a bridge to update first. Workers in the default Print JSON mode are not affected. Switch only reads the bridge file and settings, never runs them.
- While an OpenCode turn works, its working line says what runs now, such as "Running cargo test · 12s, and 2 more", or "Thinking". Shells still running come first in the side panel's Shells tab with their time, including shells OpenCode keeps running after the call that started them, and a finished group no longer says "Running 1 command".
- The OpenCode chat's Agents tab and a subagent's header show the effort each subagent runs at beside its model, such as "gpt-6.3-astra · high": the variant OpenCode reports for that subagent's session, in OpenCode's own name ("no reasoning" for `none`), or "default" when it runs at the model's own default.
- An OpenCode chat's MCP list no longer stays at "Could not load MCP server status" when its one request was dropped or could not be queued while the chat caught up; it is asked again, and a refusal from the server still shows at once.
- On macOS, menu and palette hints that are text show as written: "This tab, same session" read "This ⇥, same session", and a word that names a key (a folder called Home, say) turned into the key's symbol.
- On macOS, a working Claude tab's star no longer shows a green emoji tile for one of its frames: that frame uses a thin eight-pointed star that takes the tab's colour.

## 0.1.27 (2026-12-17)

- **Tabs show when they are working.** A Claude tab's star, in the account's colour, turns while Claude works and rests when it is done; an OpenCode chat tab shows a moving dot sphere while it works and OpenCode's logo when idle. Reduce motion keeps the marks still, with a fuller mark for working. Sessions, Workers and Codex keep their own icons, also on narrow tabs.
- **Pictures in the OpenCode chat.** Paste, drop or attach pictures as in Claude tabs; sent messages show them, also after a reload, and drafts keep them across Chat ⇄ Terminal and restarts.
- **Long pastes as cards in the OpenCode chat.** A long paste shows as one "Pasted text" card in the message box and in the conversation, deleted and undone as one piece; the model still gets the full text.
- **Open as… another account works again.** Claude Code no longer resumes a session under another account, so Switch now asks, makes a copy under the chosen account without sending anything to the model, gives it the original's name and pin, and moves the original to the Recycle Bin only after checking the copy has everything; if in doubt, the original stays.
- **Claude's question card stays still** when you tick a box, and Submit and Next are buttons. Fast clicks are kept in order, and Esc cancels what is still on its way.
- OpenCode subagents keep their names and status in the timeline and Agents panel in long sessions and when you open a chat mid-run.
- The OpenCode side panel keeps Context, Magic Context and MCP above its tabs while you scroll through cards.
- Chat reads Claude Code 2.1.351's Recently blocked list again, where a long reason now wraps over several lines; the card shows up to four lines of it.
- An OpenCode draft with only pictures counts as unfinished work when you close a tab or quit, and Copy to new chat keeps its pictures and paste cards.
- A handover into OpenCode sends on its own only the exact text you approved.

## 0.1.26 (2026-12-17)

- **Subagents in the OpenCode chat.** The side panel is now the one Claude tabs have, with Tasks, Agents, Shells and Files tabs and running counts. Agents lists the session's subagents with their state and time, and a click opens a subagent's conversation read-only inside the tab, live while it runs, with Back to where you were. Its permission and question cards are answered from there as before.
- **A compact OpenCode timeline.** Between answers, each stretch of activity is one line you can expand, such as "Edited 7 files · Ran 6 commands · Read 7 files", with a mark when a script failed. Notices fold into "N Notices", errors and interruptions always show on their own, and each subagent has its own Updated or Completed row.
- **OpenCode tabs ask for your attention.** Permissions, questions, finished or failed turns and deleted sessions give OpenCode chat tabs the same waiting mark, taskbar signal and notification as Claude tabs, with the same settings; OpenCode terminal tabs respond to bells. A request you have seen stays quiet after a restart.
- **Smoother scrolling.** The mouse wheel now glides at the display's frame rate in both chats instead of jumping about ten times a second; touchpad scrolling stays under your fingers.
- **Both chats keep your place.** Switching between Chat and Terminal, or coming back from a subagent, returns to the message you were reading, loading earlier history if needed, and a chat you return to shows new text already in place instead of scrolling down to it.
- In a Claude tab, a focused terminal drawer gets every key again, Ctrl+C included, after you clicked into the conversation.
- Earlier answers in the OpenCode chat keep their Copy button and time.
- The Working line pulses a little more visibly, with a hint of the theme's accent; reduced motion keeps it still.
- Page Up, Page Down, Home and End scroll an OpenCode conversation you clicked into, and typing moves to the message box; shortcuts like Ctrl+F leave focus where it is.
- Thin lines between the rows of an expanded file edit are gone, in both chats.

## 0.1.25 (2026-12-17)

- **Switch's own chat for OpenCode tabs, on by default.** New OpenCode tabs open in a chat view that talks to OpenCode's local server, with the look of Chat for Claude tabs: live text, reasoning and tool cards, queued messages with Take back, Stop, the choice of model, agent and variant, permission and question cards, slash commands, `/compact`, undo and redo, and a side rail with context use and cost, MCP status, to-dos, changed files with a diff, and Magic Context's panel when that plugin runs. A message is saved before it is sent, so a quit or crash neither loses nor repeats it, and tabs reopen the exact session with their draft. Settings › OpenCode › "Use Switch's own chat for new OpenCode tabs" turns it off; a choice you saved earlier is kept.
- **Chat ⇄ Terminal per OpenCode tab**, in place, from the tab strip, the tab menu and Ctrl+K. Drafts and unsent text survive the switch, and a tab reopens in the mode it had. Handovers to OpenCode start in the chat.
- **OpenCode sessions in the Sessions list and in Ctrl+K**, with an OpenCode badge, behind "Show OpenCode sessions" (on by default). `/sessions` in the chat lists the folder's sessions; "New OpenCode tab…" is in the ⋯ menu; "Open in Switch's chat" opens a terminal tab's session in the chat. Picking a session focuses a chat tab already showing it, or opens a new tab; a terminal is never reused for it, since OpenCode cannot say which session a terminal shows now.
- **Unfinished work is never dropped.** Drafts, unsent messages and unfinished answers stay with their tab or saved row and show in "Review unfinished work" (Copy, Copy to new chat, a confirmed Discard); closing, quitting and restarting to update check them first.
- **Small windows stay usable in the OpenCode chat.** Queued messages show in a compact "Queued n of m" strip with Previous, Next and Take back; a question card always keeps an option and its buttons; the message box always keeps a line. A long permission scrolls inside its card, and Allow once and Always allow turn on only once every line they approve has been shown; Esc always rejects.
- **Clearer permission and question cards in Chat for Claude tabs.** Long commands and file lists scroll in their own box with Show all, a subagent's request names the subagent, all questions of one request are on one card with one Submit, and a new card ignores clicks and keys for its first half second. Every way of focusing a card's answer field, a right-click to paste included, takes the keyboard from the terminal drawer.
- **Subtle motion in both chats**: a glide while following new text, new text and sent messages fading in, a slow "Working" pulse. Reduced motion makes it instant, and an idle or hidden chat draws nothing.
- If an OpenCode chat's history fails to load, Switch retries and the chat waits, keeping your draft, instead of looking empty and sending into the old conversation. A session deleted in OpenCode says so and offers Retry, Review unfinished work and New chat.
- A click on a menu lying over an OpenCode chat (the tab menu, account dropdowns, Settings) works again.
- A daily compatibility check runs Switch's OpenCode chat tests against each new OpenCode release (`tools/opencode-compat.ps1`, `opencode-compat.yml`).

## 0.1.24 (2026-12-15)

- **Custom handover size per tab.** Each Claude tab can override Settings › Handovers › "Hand over at" from the tab menu, the palette or a right-click on Chat's Context chip. The override follows the tab across handovers and restarts.
- **Offer a handover after a long idle.** When a large tab (80K tokens by default) is used again after its prompt cache expired, a bar offers to hand over in place instead of writing the whole context to the cache again.
- **Automatic handover is chosen by the agent** unless you pick "At the threshold" (Settings › Handovers); a saved choice is kept.
- **Handed-over sessions are cleaned up once their successor is done.** The old session stays while the new one works, then goes to the Recycle Bin (Trash on Linux and macOS). Cleanup never deletes anything for good: what cannot be recycled stays, with a notice. It keeps pinned sessions, originals whose new turns the handover note did not cover, tabs still waiting to start and tabs about to be restored, and it pauses while `config.json` is damaged or a scan is incomplete.
- **Delete asks before deleting for good.** When the Recycle Bin cannot take a session (a very long path, no Recycle Bin on the drive), Delete asks "Delete permanently?" with Cancel as the default, and the message afterwards says what actually happened. Delete acts only on the exact file you confirmed, inside an account's projects folder.
- **Remove hidden duplicates to the Recycle Bin.** Clean up duplicates › Hidden duplicates can now move ticked copies to the Recycle Bin after a confirmation; Switch checks each is the exact file it verified and that it really reached the Recycle Bin.
- **Housekeeping groups its findings by kind, largest first**, with a size summary, collapsible groups and a plain reason why each group is list-only.
- **Warnings when two accounts share one login**, in the account list, the window bar and Accounts, with Sign in beside them; a session whose owner matches no account names the owner.
- **Long pastes stay as cards** in sent Chat messages too, with Copy and Find inside them.
- **The Workers tab shows Antigravity jobs** and each job's effort, marking a runner's default as "(default)".
- Handovers into a new terminal tab work again with "Run the tabs on Switch's own copy" on, and the checked copy is pinned on every launch path on Linux and macOS.
- A handover note stays marked unopened until its new tab has really started, a new tab keeps the handover growth guard, and the idle offer no longer uses stale cache timing.
- Settings sync no longer follows links or copies login credentials into other accounts, and keeps private files private (0600) on Linux and macOS.
- JSON tabs check folder trust against the real folder, so `..` and links cannot borrow another folder's trust.
- Workers' Cancel refuses when the process changed since you confirmed it.
- A broken active copy of Claude Code falls back to the previous checked one offline; copy checks, shell calls and settings sync no longer run on the window thread.
- A ChatGPT handover whose link the shell refused stays offered at the next start.

## 0.1.23 (2026-12-14)

- **Long pastes become cards in Chat's message box.** A paste that Claude Code would show as `[Pasted text #n +m lines]` (more than 800 characters or more than two line breaks) waits as a card above what you type, with its first line, the number of lines, **Show in text field ›**, × and a click that opens it in the viewer. Claude Code still gets the whole text, as a paste of its own after what you typed.
- **Sent messages render as Markdown in Chat.** Headings, lists and task boxes, quotes and notes, tables, emphasis, strikethrough, links and code show as they would in an answer. A message whose characters Markdown would swallow (`pkg/__init__.py`, `2*3*4`) stays as typed. Copy still gives what you typed.
- **Run the tabs on Switch's own checked Claude Code** (Settings › Claude Code › Updates › "Run the tabs on Switch's own copy"). The start-up update then installs the version that passed the compatibility check into Switch's settings folder, and every `claude` Switch starts runs that copy; the system's Claude Code is never installed over. The copy is checked against its signed release before it runs, and a copy that does not match is installed again instead of run. Saved tabs wait while the copy is checked.
- **Clean up duplicates…** (the session list's archive menu and the palette) finds copies of a session (Open a copy, forks, older account copies) and sessions that were handed over and never continued, and hides the ones you tick. Hidden sessions can be restored or forgotten; nothing is deleted. On Linux and macOS it lists them but does not hide them yet.
- **Housekeeping…** (main menu, palette, Settings › Sessions) lists what sessions leave behind, with sizes: git worktrees of your session folders (branch, merged or not, unpushed commits), folders that once were worktrees, cargo build folders, handover notes and marks of sessions that are gone. It only lists, and gives the command to clean each one yourself.
- **New Codex tab…** in the palette opens Codex CLI in a folder you pick, as a tab of its own. In Codex CLI from a handover opens the same kind of tab.
- **Claude Code 2.1.341 and 2.1.346 work in Chat again.** Their lower-case prompt and rewind footers are read, so permission prompts can be answered from Chat.
- A worker job started before a handover keeps its worker, name and effort in the new session's Agents panel.
- Records of Claude Code processes that ended without cleaning up no longer make Open, the archive check or the account checks refuse; Switch removes them.
- Opening a folder, a chat folder link or the ChatGPT link no longer freezes the window when Explorer does not answer.
- Restore and Forget in Clean up duplicates no longer leave Switch busy (which blocked quitting and the update restart).
- On Windows, copying text in Chat while a picture is being sent waits instead of replacing the picture.
- Saved tabs that fail to reopen stay offered for another try, also those without a draft.
- On Linux and macOS, filtering the folder picker's recent folders by a path with slashes (`switch/bins`) finds them again.
- With reopening set to Never, tabs and drafts that an update reopens survive a crash during that reopen, and Dismiss on the recovery bar clears only the tabs it shows.
- Retrying a failed OpenCode tab no longer attaches it to the conversation another open OpenCode tab of that folder uses.

## 0.1.22 (2026-12-13)

- **The Workers tab shows Codex jobs again.** Since claude-workers bridge 4.2.0, Codex workers log in the `codex app-server` format, which the Workers tab skipped, so their jobs looked empty. It now reads that format as well as the older `codex exec --json` one: the worker's messages, commands while they run and when they end (with a short output preview), file edits, tool calls, plan steps and errors. A turn that ends without completing shows as failed.

## 0.1.21 (2026-12-09)

- **Use your own Claude Code version.** With "Update Claude Code to the newest tested version" off (Settings › Claude Code › Updates), Switch uses whatever `claude` is installed and blocks nothing, JSON mode included: when that version, or one a tab runs, has not passed the compatibility check, it says once for that version (across starts and windows) that its screens were not checked against it. The list of passed versions is still read in the background, so Settings and the tabs' tips stay current.
- **Goals end when Claude says the goal is met, and keep going until then.** A `GOAL STATUS: MET` answer ends the goal even when the terminal's screen cannot be read: Switch waits up to five minutes for the turn to settle (a Stop hook can still send Claude on) before it takes it. A goal no longer pauses while a turn, a background shell, an agent or a long transcript is still being written, while Claude waits for something, when a reminder's turn cannot be found, or when a question or permission prompt took the reminder back before it was entered: it waits, or sends the reminder again. Reminders about work that still runs, and checks on what Claude said it waits for, no longer count toward the reminder limit; after six checks on what Claude waits for, the checks come at doubling intervals, up to every two hours, however soon Claude says to look again. A reminder is never sent again within a minute of the last one. Pressing Esc in the terminal while a reminder's turn runs pauses the goal, as Pause does.
- **Chat reads Claude Code 2.1.340's new screens.** Its questions and forms ("Ask · Colour", "Type something else", the new tab row and review), permission prompts, rewind list, blocked-call list and running shell card all read again, and the older layouts still do. Where 2.1.340 has no "Chat about this", the question card no longer offers it.
- Claude Code 2.1.340 no longer shows option previews (it asks Claude to put them in the descriptions or the reply), so a question from it never has a preview box beside the options.
- **In-place handovers work when Claude Code runs in a subfolder of the session's project.** Such a tab now follows Claude Code to its new session after `/clear`, and the handover note is sent there. Before, the handover stopped on an empty session. An automatic handover that stopped after `/clear` asks next time, also in a reopened tab, instead of starting again at once.
- Agents that ended no longer show "Waiting" for hours, also when their end was reported in another way or to the agent that launched them. An agent sent a message after it ended counts as running again.
- Agent cards in the side panel keep one height: a long last call is cut with "…", and a finished card is as tall as a running one, so the cards below no longer move while agents work.
- On Linux, a session no longer reads as not running after the system clock is set forward (an NTP time sync), and a lost terminal's Claude Code is still found.
- On Linux and macOS, Switch's own folder is readable by you alone, and so are saved tabs, marks and handover notes, whatever the system's default. Folders it makes elsewhere (under `~/.claude`, in a project) keep the system's default.
- On Linux and macOS, a home folder that is itself a link (to another disk, say) works: Claude Code's files under `~/.claude` are written instead of refused.
- The rollover note names, next to each running workers job, how the next session fetches its result (`result`) and steers it (`message`).
- Ctrl+Shift+F (Command+F on a Mac) opens Chat's search again while you type in the message box.
- On Windows, a whole path in Chat, such as `C:\Users\you\Desktop\folder\file.zip`, is now a link: a click shows the file selected in its folder, also when its name holds a comma. A file outside the session's folder is only shown there, never opened, from Chat and from the Outputs list alike. Archives and programs in the session folder are shown in their folder too.
- The session list's scrollbar, and the folder list's in New session, widen when the mouse is over them, not only while dragged.

## 0.1.20 (2026-12-09)

- **Claude Switch runs on Linux and macOS.** Linux: `claude-switch-x86_64.AppImage`, for x86-64 systems with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later), on Wayland or X11. It has a tray icon and desktop notices where the desktop offers them, and updates itself like the Windows build. macOS: a disk image (and a zip) for Apple silicon, macOS 11 or newer. It has a menu bar icon, About, Settings and Quit (Command+Q) in the app menu, Command keys, pasted pictures, the Claude Code login read from the Keychain, and self-update. On both, CLI sessions always open in tabs.
- **Import sessions** (main menu and palette): pick a `.claude` folder copied from another computer, Windows or Linux, and its sessions are listed with the same names and search as the main window. For each old project folder you say once where it goes on this computer and what the old home folder is now; each ticked session is then handed over there, its note checked for paths left in the old form. Nothing is written in the copied folder, a missing target folder is made, and the folder you imported from is remembered for next time.
- **No click, key or tick waits on the disk.** Settings, saved tabs and marks are written in the background. A setting changed while a save is under way is saved after it instead of being lost.
- When neither a notice nor the taskbar flash can reach you, a toast in the window says what needs you.
- "Put back" for a missing `claude` says when `~/.local/bin/claude` is a link to a version that is gone, instead of saying nothing was changed.
- The window no longer freezes for seconds on a busy machine while Switch works out which process a tab runs.
- A settings save that fails keeps the changes made while it ran, and says the change was not saved.
- A summary that Claude Code refuses says Claude Code's own reason (for example a subscription it cannot use), not only its exit status.
- Reading an installed Claude Code's version no longer fails now and then with "text file busy" on Linux and macOS.

## 0.1.19 (2026-12-07)

- **Questions and plans in a JSON tab show at once.** When Claude asks a question or wants a plan approved, the card is drawn from Claude Code's request itself, with every option, several choices and your own text, or the plan with Approve and Keep planning. Before, the card could stay stuck on a placeholder that offered only No. JSON tabs no longer offer "Open terminal", Esc on a request declines only that request and never stops the turn or its subagents, and a subagent's permission request gets a normal Yes/No card.
- **A session whose paths are too long for the Recycle Bin is deleted completely.** Windows no longer asks to delete it for good and then leaves the long-named files behind, and the automatic delete after a handover no longer keeps such a session as a duplicate.

## 0.1.18 (2026-12-07)

- **The session list's scrollbar works with the mouse.** Drag the thumb to scroll, or press the track to page (it repeats while held). Before, only the wheel moved the list.

## 0.1.17 (2026-12-07)

- **Switch works with Claude Code alone.** Claude (Haiku) writes handover summaries on the session's own account, and search summaries on the account set for Claude workers. OpenCode and claude-workers are asked about once, tested before use, and can be changed in Settings; an OpenCode model you approved before stays in use. If OpenCode fails, an automatic handover is written by Claude and says so, and the dialog offers "Do it with Claude instead".
- **Settings › Workers** shows each worker: what runs it, whose plan pays, its model and effort, with a Test button.
- **Hand over into Codex CLI or the ChatGPT app** from "Open in…", when they are installed.
- **Automatic handover at 250K tokens by default, never earlier, never twice in a row.** "Hand over at" takes a token count (the default) or a percentage (now from 25 %), so a hand-set 25 % is no longer dropped for Claude Code's point. The "Earlier, when quiet" point is gone: it started handovers while agents still ran. A session whose handover was dropped is not handed over or asked about again until its context has grown. A setup that never chose a point handed over where Claude Code would compact; it now hands over at 250K tokens. Choose "Where Claude Code would compact" under Settings › Handovers to keep the old point. A percentage of 25 to 39 that older versions ignored now applies. With the "Agent" moment the agent can still bring it forward from 90 % of the point.
- **Handovers leave no duplicate.** The original session goes to the Recycle Bin once the new one is verified, in place and in a new tab, automatic or from the dialog (its box is now on by default). The bookkeeping Claude Code writes to the old transcript at `/clear` no longer counts as a change that keeps it. `claude-switch compact --open` deletes the original too, and automatic handovers have no setting to keep it. The original is kept while it runs, is open in a tab, is pinned, or has turns the summary does not cover. "In OpenCode", "In Codex CLI" and "In ChatGPT app" never delete it. A handover from `/switch-compact` or Chat's Handover chip deletes the original too.
- **Moving a session to another account leaves no duplicate.** When a tab goes on in Claude Code's copy for the other account, the copy takes the original's name and pin, and the original goes to the Recycle Bin. "Open a copy" with delete carries the name and pin too.
- **A session that cannot go to the Recycle Bin is kept.** When Switch deletes an original by itself after a handover and its drive has no Recycle Bin, deletes files at once, or has a Recycle Bin too small for it, the session is kept with the reason instead of Windows asking to delete it for good. Your own Delete in the list is unchanged.
- **Restart to update** waits for a summary run for search by meaning and for tabs with background work; an idle tab without any no longer holds it.
- **Summarize for search by meaning runs in the background**, with its progress and Cancel in the strip above the session list instead of a dialog.
- **Jump lines in Chat:** a mark at the right edge for each message you sent; the one in view is highlighted, pointing shows its first line, a click scrolls to it, and the top mark loads earlier messages.
- A returned draft no longer comes into the box while an effort change runs or history loads a page, and after `/clear` the model chip reads the new chat's header again.
- Goal reminders, sends, sleep and automatic handovers wait for a subagent that waits on its own background work, as for a running one; a workflow run with no end and no write for two minutes (30 minutes while an agent has a command open) no longer holds them for ever (its row says Unknown and why).
- A tab whose terminal ended while Claude Code ran is no longer let go when Windows' process list cannot be read for a moment.
- With two tabs on one session, a handover continues in the tab it was asked from, and its progress card moves with it.
- An update restart can no longer lose its reopened tabs to another Claude Switch window, a slow exit or "Reopen tabs: Never".
- A release copy that cannot be opened for updating says why on the update row.
- JSON tabs wait for your claude.ai connectors (such as artifacts) for up to 5 seconds at start before the first request, and Chat says so when they are not connected.
- **Settings › Workers lists every outside piece Switch uses**, found or not, with its version, and what is off without it.
- **MCP servers of every account** are listed under Settings › Claude Code › Status and can be changed there: check each server's connection, remove it from one account or all, copy a user server to every account, and choose whether its tools always load, all through `claude mcp`. Every change asks first; one that stops halfway is offered under Restore.
- The account drop-down shows each account's colour dot; the Workers tab has Copy output and shows wrapped shell commands as the shell reads them.
- **Find in Chat** (Ctrl+Shift+F) and **Copy** on every answer; a selection across blocks copies Markdown.
- **Slash commands from Chat.** A command followed by several lines goes as one paste. Panel commands such as `/mcp` and `/config` open in the terminal drawer; in JSON tabs they open Switch's own pages. A message waits when Chat finds no input line instead of stopping.
- **Keep background commands running** (on by default). Background tasks carried over a handover show in the side panel, and a goal no longer pauses while its background work runs.
- A welcome screen on first start, and the share-or-separate question when adding an account.
- Fewer dead ends: a refused open checks again once and offers Check again; a stopped handover's card offers Open handover, Show terminal and Try again.
- Smaller: Undo in single-line fields, the Menu key, shortcuts in tooltips, the updater's install lock.
- Wording: one vocabulary for the handover feature ("Hand over…", "automatic handover"), reminders instead of nudges, and plainer Chat refusals that say whether the message was sent. The goal dialog explains the follow-ups and starts with "Start goal"; "Set goal" and "Edit goal" are in the palette. A new toast says which view new tabs open in. The list modes and grouping button have tooltips and the narrow search toggle reads "Text".

## 0.1.16 (2026-12-04)

- **Shift on a session's menu opens it in JSON mode.** While Shift is held, "Open in CLI" and
  "Open as…" read "Open in JSON mode" and "Open in JSON mode as…" and switch back when it is
  released; "Open in Desktop" goes quiet meanwhile. The separate entry 0.1.15 added is gone.
- **Handovers keep what you had.** A handover you start keeps the agent the session ran as, or
  says why it cannot; an automatic rollover into a new tab does too. An in-place handover keeps
  the Details panel open. The Compact and open dialog has the "Open in JSON mode" box for a
  handover into a new tab. A stopped automatic handover in a JSON tab no longer also opens the
  handover dialog: it waits until Claude Code is at rest and goes on with the saved summary.
- **The model chip follows `/model`**, in terminal and JSON tabs.
- A message with a pasted picture no longer stays shown as queued after it was sent.
- **Question cards** show each option's whole description and keep one size while you answer a
  question of several parts.
- **Folder paths in Chat are links**: a click opens the folder in Explorer. Files you named in
  your own messages are links too.
- **Continue after the usage limit** (Settings › Chat, off by default): when Claude Code stops on
  its usage limit and does not continue by itself, Switch continues once the limit resets, holds
  a running goal's reminders until then, and shows when it will go with a Cancel button. It is off
  until a real limit has been seen with it.
- Fixes from four Fable reviews: updates (a withdrawn Claude Code version stays refused, the
  remembered list follows the update address, quieter failed checks at start), JSON tabs (Auto
  mode, the switch to the terminal, folder spelling, renames), handovers and goals (rollover
  notes, nudge times and durations, monitors), and the panel, agents list and Workers tab.
- Checked against Claude Code 2.1.336: new recordings of every screen and JSON script, which
  found and fixed a queue hint read as typed text.

## 0.1.15 (2026-12-03)

- **No more flashing cards while Claude works.** A card that said "✗ 0 permissions denied" no
  longer flashes over the message box each time a shell command runs for a few seconds. Run in
  background stays on the command's own line, and the card offers it only when that line is out
  of view.
- The denied-permissions count no longer shows twice for a moment under the Run in background
  card.

- **A handover no longer moves you to another tab.** A handover that continues in place now runs
  in its own tab while you keep working in the tab you are in. Switch only asks you to show that
  tab when that is the only fix: you switched it to the terminal view, or Claude Code missed an
  Enter and you need to choose **Press Enter**.
- In-place handovers in terminal and JSON tabs now keep Ultracode as you set it. The handover
  goes straight into the cleared session as its first message. A handover into a new tab still
  starts with Ultracode off.
- **Handovers in several tabs no longer wait for each other.** Each runs in its own tab at once,
  so one held up in one tab (waiting for you to show it, say) no longer holds every other tab's.
  A second handover of a session whose handover is still continuing in its tab, or still waiting
  in a message box for you to send it, is refused, with the reason, instead of starting a second
  continuation. When several handovers wait at once, the "Handover waiting" bar always speaks of
  one that still waits. A handover you ask for (from the dialog or `/switch-compact`) while an
  automatic rollover of that session is being made goes ahead when the session has changed since
  that rollover started, instead of being refused while the rollover would be dropped anyway.
- **An automatic rollover no longer gives up for something you could not see.** Before it pays
  for a summary, it checks the tab for a draft or picture in the message box, a subagent's
  conversation left open, or (after a rollover there stopped for it) the terminal view. While one
  is there it waits, and the tab's mark and a notice say what for. If a rollover in a tab behind
  still stops for one of these, Switch tries again by itself once it is gone, with the summary it
  already made as long as the conversation has not moved on, instead of asking with the dialog
  from then on; if it moves on just before the rollover continues, a new summary is made the same
  way. A rollover no longer pays for a summary while a handover of the same session is still
  continuing in another tab or waiting in a message box.
- A goal's first message now also waits until the tab's latest records are read, so it cannot go
  into a turn that a background report started a moment earlier.
- A message sent with **Send now** or **Send anyway** while an effort change was ahead is checked
  again against the screen when its turn comes, so it no longer goes into a turn that started in
  the meantime.
- When a queued effort change fails or the queue is interrupted, your drafts and commands come
  back one by one as unsent drafts instead of joined into one text (where a command could have
  turned the whole text into one slash command). The draft you were typing is left as it was, and
  the unsent drafts are kept when the tab sleeps or Switch closes, also while a handover's first
  message waits in the box.
- The Workers tab no longer blanks a worker's whole output because of one line in another format,
  even when that line comes first, nor takes a few such lines early on for the worker's format.
  An error line in another format is now shown instead of hidden.

- **Updates.** A Claude Switch update that could not be installed (a folder Switch cannot write
  to, an older copy still running in another window) is no longer downloaded and failed again at
  every start: the automatic check leaves that version alone for a day, Settings › Claude Code ›
  Updates and About say why, and **Check for updates** tries it at once. A newer version is taken
  as usual.
- A second Switch window that becomes the main one (its first window closed) can now check for
  Switch updates.
- **Restart to update** keeps a `--theme light|dark` the window was started with.
- A handover from `/switch-compact` or `claude-switch compact --open` that arrives while Claude
  Code's installer runs at the start now waits for it (up to 30 seconds; after that you are told
  Claude Code is being updated and the handover was not opened, and the saved handover is kept)
  instead of starting Claude Code under the installer.
- After Switch updated itself, a handover request whose version does not match the window says
  so plainly: from a newer Switch, reopen Switch; from an older one (started before the update),
  run it again. A request whose version cannot be read no longer claims to be from a newer one.
- Claude Code versions are now marked as checked only by checking the released Switch, and a new
  Switch release is offered only once all its files, including that list, are in place. The list
  no longer disappears for a moment while a new release is made.

In JSON mode (Settings › Chat › "Chat talks to Claude Code": "Directly (JSON)", off by default):

- **Quitting Switch ends Claude Code in JSON tabs.** Before, Claude Code could keep running out of
  sight after Switch closed, with a background shell or an unanswered request. Switch now closes
  its window and ends those as it does for a closed tab, which can take up to 12 seconds.
- **A message is never lost when Claude Code ends.** If Claude Code ends before it takes a message
  (one sent while it started, or one waiting behind a running turn), the text goes back into the
  message box, before anything you typed since. A message Claude Code had already taken does not
  come back, and Switch's own messages (a goal's reminder) never go into your box. Quitting Switch
  keeps such messages too: they come back as unsent drafts when the tab is reopened, never sent by
  themselves. Closing a tab that holds one now asks first and says it is not sent.
- A command from a chip or a menu (Clear, Compact, an effort level) no longer comes back into the
  message box when Claude Code ends before running it, where it went before your draft and turned
  the two into one command.
- If Claude Code does not answer when it starts, Send now keeps your message in the box and says
  why. Before, the message waited with no notice.
- When Claude Code ends by itself, the tab now says so at once. Before, the next message could go
  to a program that had already ended.
- A handover's first message now goes before anything you typed while the new tab started.
- When Claude asks two questions or makes two calls in one message, each card now shows and
  answers its own call. Before, the card could show the second command under the first title, or
  answer the first question with the second question's text.
- A request Chat cannot read, even a very large one, now shows a card or a notice. Before, the
  turn could wait with nothing on screen. For a very large request, the card answers only the
  request's own id, never one found inside the call's input; when that cannot be told, the notice
  is shown instead.
- After a turn's end Chat could not read, the tab can rest again (sleep, move to the terminal,
  goals and automatic handover had waited until it was closed), and Stop can be pressed again.
- Stopping a turn no longer drops the next turn's request without answering it, also when an
  earlier Stop's answer comes late.
- With two calls in one message, the "waits" mark is on the call the card asks about.
- After `/clear`, a first message sent more than 10 seconds later no longer stops the tab with
  "Claude Code named another session".
- "Rewind to here…" on a prompt with large pictures reads that prompt faster and with less
  memory, and the card's choices no longer read the transcript again.
- **A goal no longer pauses for long background work.** While a background task, shell or
  subagent runs, the goal waits; after 20 minutes it nudges Claude once, naming what still runs,
  to check on it, go on with other work, or say it is waiting. Further nudges for the same work
  come after 40, 80 and then every 120 minutes, and start over at 20 when the work changes or
  Claude does something in between. The goal line shows when the next nudge is due. Nudges never
  go into a running turn, over a card or beside a draft, and count toward the reminder limits.
  If Claude answers that it is waiting while the work still runs, the nudges go on by the same
  schedule instead of falling silent. Settings › Chat › Nudge a waiting goal after: **Off** turns
  these nudges off too; the goal then waits quietly without pausing.
- **`/plan` works in JSON tabs.** Claude Code answered "/plan isn't available in this
  environment." Switch now turns plan mode on itself, as the mode chip does. `/plan <text>` turns
  it on and then sends the text as your message once Claude Code has accepted plan mode; if
  Claude Code refuses or does not answer, the line goes back into the box.
- Commands Claude Code refuses in JSON tabs are no longer sent. The line stays in the box with
  what to use instead: `/rewind` points to "Rewind to here…" on the message, `/resume` opens the
  Sessions list, `/theme` opens Settings › Appearance, and `/vim` says the box has no Vim mode.
  Other built-in commands that the running Claude Code does not offer in JSON mode say they need
  the terminal. The command menu lists `/plan` and leaves these out.

- **Open one session in JSON mode.** Shift+double-click a session in the list, or choose
  **Open in JSON mode as…** in its right-click menu and pick an account, to open it with Chat
  talking to Claude Code directly, whatever Settings › Chat says. It is for that opening only:
  when the tab is reopened later (a restart, waking after sleep), it follows the setting again.
  A plain double-click opens as before, and a session already open in a tab shows that tab.
  The New session dialog has the same as a tick box, **Open in JSON mode**, beside Start: off
  each time the dialog opens, shown only while Chat talks to Claude Code through the terminal,
  and for the CLI only.

## 0.1.14 (2026-12-03)

- Chat and Session Details show Claude Code monitors under Shells, with their start time,
  state and running count, including across a same-process session change or handover.
  A waiting goal shows how many monitors can wake it. While one runs, its nudge waits
  until both the ordinary deadline and two hours after the latest WAITING answer have passed.

- The Workers tab shows Codex CLI reports with their paragraph breaks, file changes, and commands.
  Each completed command appears once without its shell wrapper, with its exit code or **Declined**
  status and a preview of the end of its output. Unfinished commands, MCP calls, and the current
  plan stay visible after a job stops. Empty and unreadable logs finish loading with an explanation.

## 0.1.13 (2026-12-03)

- Waiting goals now check back on external work such as CI. The goal line shows the local
  nudge time. Settings › Chat lets you change the 30-minute default or turn nudges off.
- Chat and Session view now highlight the Tasks, Agents and Shells badges while work is running.
  An Agents badge of **3 / 12** means three of the twelve cards are running or waiting.

- Switch's own `/rename` after an in-place handover no longer shows as a command row in Chat;
  the confirmed session name is on the handover divider instead.
  JSON tabs now show the name on the same divider when Claude Code confirms the handover rename.
  Renames you type yourself and unsuccessful rename commands stay in the conversation.

- An in-place rollover now starts when the agent finishes its ready note or the fixed hard
  point is reached at turn end. Background jobs keep running through `/clear`. Rollover notes
  now request each job's purpose and ID. A new-tab rollover shows **Waiting for background work**
  and uses the latest note when the jobs finish.

## 0.1.12 (2026-12-03)

- **Claude Switch updates itself.** It checks at startup and prepares verified updates in the
  background, downloaded only from this project's GitHub release, with the size and SHA-256
  checked. Choose **Restart to update** when work is finished, or reopen the app later; tabs and
  drafts come back. Automatic updates can be turned off in Settings, and About can check on
  demand. This release must be installed by hand once; later ones arrive by themselves.
- **Chat shows a handover as it happens.** A card at the end of the old conversation follows
  the summary, saved file, fresh session and first message. If a step stops, its reason stays
  until dismissed. A completed handover leaves a divider at the start of the new conversation.
  **Open** there shows the old transcript when it is still available.
- **JSON mode: Chat can talk to Claude Code directly.** Settings › Chat › "Directly (JSON)" runs a
  Chat tab's Claude Code over its stream protocol instead of reading its terminal. Off by default; it
  becomes the default only when fully built. It has a queue with Cancel and Send now, Stop that ends
  only the turn and gives queued text back, permission and question cards, pictures, rewind, the
  model and effort chips, goals and handovers. It does not have MCP tasks: Claude Code turns them off
  outside its terminal, so a long MCP tool holds the turn (see the warning below).
- **JSON tabs run on every Claude Code version the compatibility check passed**, the same list the
  start-up update uses, not only on the version they were built with. A withdrawn version is refused,
  and a refused tab names the version and says how to reopen it in the terminal.
- **Auto mode in JSON tabs.** The permission chip cycles Default, Accept edits, Plan, Auto, as the
  terminal's Shift+Tab does. If Claude Code refuses Auto (turned off in its settings), Chat says so
  and skips Auto for that session.
- **Switching a JSON tab to the terminal during a turn asks.** "Switch when the turn ends" (the
  default), "Stop the turn and switch", or Cancel; background work is never stopped, and while it
  runs only waiting is offered. The composer's Terminal chip does the same as the layout button, and
  the "Not moved" notice goes after a few seconds.
- **MCP task cards name their worker.** A `workers/run` job's card shows the worker, effort and job
  label (never the prompt), and expands to its folder, status, times and the first lines of the
  result.
- **Chat's panel tabs look like Session view's**, pills with a count badge, and the panel has a real
  scrollbar: wider on hover, draggable, a click on the track moves a page.
- **JSON tab fixes.** A folder typed or picked with a trailing backslash no longer leaves a new tab
  on "Reading the conversation…" with "os error 3"; that line no longer overlaps "Working…"; a JSON
  tab takes Claude Code's session title; a permission request declined because its tab was closed is
  explained when the tab opens again.
- **Usage warnings come once.** A reset time that moves by a second no longer counts as a new window.

- **The worker bridge's new names.** The bridge (now `claude-workers`, version 4.0.0) moved its worker
  list to `.config\claude-workers\workers.json` and its job folder to `%TEMP%\claude-workers`. The Workers
  tab and the account setting for Claude Code workers read and write the new places. Use this
  version only with bridge 4.0.0 or later: an older bridge is no longer seen.

- **JSON Chat offers to switch to the terminal for MCP tasks.** It warns once when the
  session has used server-side tasks or calls a tool known to use them. Ordinary MCP calls
  do not trigger the warning.

- **Agents, MCP tasks and Ultracode workflow runs share one list of cards** in Session view
  and Chat. Running and waiting work comes first, then the newest start. Expand an MCP task
  or workflow for details; an OpenCode task's **Output** opens the job in Workers.

- **Chat's effort choices change only this session.** Claude Code saves a typed `/effort <level>`
  as the account's default for every new session; Chat now sets the level in Claude Code's own
  effort panel with its "this session only" key and waits for Claude Code to confirm it, also when
  chosen right after another command, and an `/effort <level>` line is never pasted.
- **Ultracode is Claude Code's own switch.** The effort menu's Ultracode turns on Claude Code's
  session Ultracode with `/effort ultracode` (and off with `/effort ultracode off`), as typing it in
  the terminal does; messages are no longer sent with an extra line `ultracode`. The menu's check
  mark shows what Claude Code's screen says, and the effort chip turns purple while it is on. A
  woken tab starts without it, as Claude Code does. JSON tabs offer it too, while Claude Code says
  the session can have it. A handover never carries it on: continued in the same tab, where
  Claude Code would keep it over `/clear`, Switch turns it off before the handover's first
  message.
- **A tab that Claude Code still compacts by itself says so.** With automatic handover on, a tab
  started before it was turned on keeps Claude Code's own compaction until it is reopened; it now
  tells you once, in its message box.
- **A key in the message box draws only the box's text.** Typing, deleting or moving the caret
  repaints just the text field instead of the whole window: about 0.15 ms from key to screen
  instead of 4 to 5 ms, and 0.3 ms instead of 5 ms with every core busy.
- **Claude Code is updated at Switch's start, only to versions the compatibility check passed.**
  Before any tab opens, Switch looks up the versions the daily check passed (at most 5 seconds;
  an answer from the last three hours is reused) and, when a newer one exists and no Claude Code
  runs, installs exactly that version with Claude Code's own installer in a window with "Skip this
  time"; then the tabs open and a notice names the version. Reopen and New session pressed
  meanwhile wait and open after it. Never a downgrade; without a network the tabs open on the
  installed version and Switch says why once. Settings › Claude Code › Updates switches it off and
  sets the address (GitHub by default, or a mirror).
- **Each tab shows the Claude Code version it runs, and Claude Code's own updates can be
  switched off.** A tab's tip names its version, and a tab on a version newer than the newest
  checked one is pointed out once. Settings › Claude Code › Updates › Claude Code updates off
  writes `DISABLE_AUTOUPDATER` into every account's settings (backed up first; an account that
  already has it is left as it is): Claude Code's installer ignores the old `autoUpdates` switch.
- **Typing is immediate again, also under load.** A key in the message box or the terminal does
  only its own work before it is drawn. Since 0.1.10 every key in the message box saved the open
  tabs to disk first (its draft had changed), and every key and terminal echo ran Chat's checks
  before the frame; the draft is now saved 1.5 s after typing, on a thread of its own, and the
  checks run right after the frame, at most ten times a second while you type.
- **A tab whose terminal ended while Claude Code still runs keeps its session.** Switch learns its
  session anyway, keeps it in the saved tabs and in Chat, and says what happened; a Claude tab that
  never learns its session writes what was compared to `tab-identity.log`.
- **Handover points count from the model's whole context, with an earlier point for quiet
  moments.** Settings › Handovers › Roll over at now means a share of the model's context (40% of
  Opus 5.5's 1M is 400K), no longer of Claude Code's compaction window (40% of a 400K window was
  160K); a percentage you had set keeps its number and Switch says once what it means now. New:
  Earlier, when quiet, from (off by default) starts a handover sooner when the turn has ended and
  nothing was typed or written for Quiet means (3 minutes), and the page shows where Claude Code
  would compact in tabs without automatic handover.
- **A handover no longer steals the focus.** A handover from `/switch-compact`, `compact --open` or
  the automatic handover's agent flashes Switch's taskbar button (and shows a tray notice while
  Switch is hidden in the tray) instead of bringing the window to the front over other apps.
- **Every session in the list shows its account's colour.** A stopped session's dot is the account
  it last ran as; a running session has a ring around its dot.
- **An address copied from the browser's address bar pastes as the address.** Chrome copies its
  address bar as a link titled with the page, and Chat's message box pasted
  `[Page title](https://…)`; when the copied text is one address alone, it now goes in as copied.
- **Your own messages in Chat render only web links and code.** `[label](url)` shows the label
  when it has text, has no title and points to an address Switch can open. Hover shows the
  address; bare web addresses can be links too. Code can be inline or fenced; an opening fence
  may have at most one info word, such as `rust`. Other Markdown, including emphasis, lists and
  rules, leaves the whole message as typed, as does anything that would lose characters from
  a path or glob. Copy message and Branch keep the original text.
- **Chat's message time shows with the message's buttons.** The small time under a prompt or answer
  now appears with Copy, Rewind and Branch (pointing at the message, or under the newest answer)
  instead of always.
- **Workflows and agents launched long ago keep their rows.** A workflow still running whose
  launch lay before the session's last 256 KB disappeared from the Agents page once the tab was read
  again; an old agent's end could be missed the same way. The history before is now scanned for
  background work when a tab's transcript is opened.
- **An agent sent a new message after it finished shows as running again.** The Agents page and
  Chat's Details kept showing Finished for an agent revived by SendMessage until its next end.
- **Writing to Claude no longer pauses the goal.** A message of yours leaves the goal running (its
  count of reminders in a row starts again), and a message to a blocked goal is the answer that
  takes it up again. Stop and Pause still pause it, now also in JSON-mode tabs.
- **A goal set while Claude works reaches Claude.** Its first message, which tells Claude the goal,
  now goes when that turn ends even while background work (shells, agents, tasks) still runs; only
  the reminders after it wait for that work. Before, such a goal could wait for good.
- **A new session's model chip names its model.** Before the first answer it read just "Model"; it
  now names the model Claude Code's header names (or the one the tab was started with) until the
  conversation says otherwise.
- **Ctrl+Shift+V pastes plain text in Chat**, as in most apps and Switch's terminal: the text as
  copied, never converted to Markdown. A picture is pasted with Ctrl+V (when the clipboard holds
  only a picture) or Attach… → Paste picture.
- Development: the daily Claude Code compatibility check signs in with a subscription token
  (`CLAUDE_CODE_OAUTH_TOKEN`, from `claude setup-token`) when the repository has one, and with the
  API key otherwise (`recorder compat --oauth-token-env`); neither ever reaches the build, and the
  recorder replaces any copy of it in what it uploads. JSON-mode recordings that run past their
  time limit are said in the version's issue as "did not finish", once per version.

## 0.1.11 (2026-12-01)

- **Split panes show in Chat too.** A tab split in the terminal layout gets a switcher in Chat's
  terminal drawer, "Claude · tiles · server", to look at and type into a shell without leaving Chat.
  A shell keeps its own size (Shift+wheel scrolls it sideways), and anything Claude Code asks, Stop
  and Press Enter bring Claude's terminal back, without passing it the keys meant for the shell.
  Those keys no longer land in the message box either (Enter could send them to Claude): Chat takes
  no key until you click, and says so.
- **Idle Claude tabs give their memory back.** A tab hidden and idle for 5 minutes, with nothing
  running, has its Claude Code paged out (it keeps running; Settings › Sessions to turn off). A new
  setting there, off by default, can also make tabs idle for a while sleep: Claude Code ends and
  resumes the session when the tab is shown, with the message box as it was. Never with work running
  or with a model, effort or folder chosen in that session, and only from Claude Code's idle, empty
  prompt.
- **Less CPU while idle and while Claude works.** Chat's checks run when something happens (input,
  output, a timer) instead of on every frame, and a frame no longer asks for the next one; settings
  files are read only when they change; a goal is checked once a second; Claude Code's spinner in
  the title no longer redraws the session list; a growing session's size is counted at most every
  30 s, only while the details show.
- **Rollover: the agent can choose the moment.** Settings › Handovers › Rollover moment: with "Chosen by
  the agent", an agent that ends a turn with `ROLLOVER: READY` from 90% of the threshold rolls over
  then, with its own note on top of the handover; at the threshold Switch first asks it once for that
  note. Tabs started in that mode are told when the window opens (a hook line after a tool call), are
  asked for the note before a long turn ends, and a turn that runs past the hard limit is stopped after
  its current tool. The default, "At the threshold", works as before, with no hooks.
- **Ultracode workflows are listed like in the desktop app.** The Agents page and Chat's Details show
  one row per workflow run: its name, description, state (Running, Completed, Failed, Stopped,
  or Unknown once the Claude Code that ran it is gone), time
  and "3 running · 7 of 12 done · 1 failed". Expanded, it lists the phases and each agent under its
  phase with its model, state and, while it runs, its last tool; a click opens that agent's
  transcript. A resumed run is one row.
- **A subagent waiting on its own background work says "Waiting", not "Finished".** When Claude Code
  notes that an agent stopped while its shells, monitors or agents still run, its card shows Waiting
  (a half-filled mark) with the running ones and it can still be messaged. If Claude Code exits
  meanwhile the card says Unknown and why.
- **Agents show their effort level.** An agent's card, and each agent of a workflow row, shows the
  effort it runs at (low to max) after its model, read from its own transcript.
- The session details use the toolkit's label and value grid (a long About text wraps), and the message box's notice is the toolkit's InfoBar: its text wraps and its buttons keep their actions.
- Toolkit pieces replace hand-drawn ones: the delete rows of the session menu are in the error colour, "Open as…" has a heading per account, and the archive check boxes look like the toolkit's.
- **Small fixes.** A notice queued behind a balloon Windows dropped now shows by itself, also in an idle window, two Chat messages
  lost their stray spaces, and of two accounts that changed the same setting the newer edit is kept.
- **Old `.claude.json` backups lose their secrets.** Backups written by earlier builds are scrubbed
  once (API key, sign-in, MCP `env` and `headers`), as new ones already are.
- **Smaller fixes from the review.** Settings > Claude Code > Status reads a `.claude.json` or
  `settings.json` that starts with a byte-order mark or is over 8 MiB; backups of `.claude.json`
  no longer keep an API key, the sign-in or MCP servers' secrets; two accounts that changed
  different settings between syncs both keep their change; a quoted phrase in conversation search is
  matched as a phrase; a Windows balloon that was never ended no longer holds back later notices
  (and a session named "Usage" keeps its notice); a scan that could not read a folder no longer
  drops tabs from the reopen offer; an agent message that may have gone says so; a command with
  attachments whose line is too long, or whose attached path cannot be passed, says so; a handover
  left in the message box after a stopped `/clear` and sent later keeps an original that was worked
  on meanwhile instead of deleting it; a sleeping tab on a 200K model no longer repeats the
  rollover's small-window notice at every wake; a goal set late in a long session is no longer paused while Switch is still reading the transcript.

- **Paste into Chat's message box keeps ordinary text.** Rich-text paste no longer doubles backslashes
  or escapes `_`, `$` and `&`, no longer makes Google Docs text bold or a single spreadsheet cell a
  table, and leaves shell lines, slash commands and a lone code span as copied. The right-click menu
  has **Paste as plain text**.
- **Session view lists MCP tasks again** (on its Agents page), the Ultracode "Queued" bubble goes when
  its message is handed to the turn, Chat's panel opens on the first tab that has something, and a
  tab click no longer closes the panel in a narrow window. Handover and usage notices name the
  session (and open its tab) instead of repeating the app's name.
- **Idle tabs: trimming and sleeping now work for tabs left while they worked.** A tab hidden in the
  middle of a turn was never seen idle again; it is now read at each look. A tab with a pasted picture
  in its box or a permission mode set in Claude Code no longer sleeps, Ultracode stays on after a
  wake, and sleeping asks Claude Code to leave with `/exit` before ending it.

- **A handover no longer leaves an empty session after `/clear` when a step runs late.** Following
  the new session gets one more try, a moment in which the session cannot be read no longer stops
  it, and a handover that stops after `/clear` waits in the new session's message box (also when
  the tab gets there later); sending it from there links it as the handover, with its goal and the
  original's deletion. "Delete the original afterwards" now waits for the tab to show the new
  session instead of keeping the original. A new tab that ends right after starting still deletes
  the original as asked, and of two unopened handovers of one session the newer is offered.
  its current tool. The default, "At the threshold", works as before, with no hooks. The agent mode
  needs a 1M-context model: a tab on a 200K window rolls over at the fixed point, and says so once.
- **Handover pin fixes.** A new tab that closes before Claude Code writes its session no longer
  leaves the original marked "Handed over" to a session that never existed; and when the moved
  pin could not be saved yet, the kept original's notice says so instead of "Unpin it first".
- **Goal fixes.** The notice Switch sends alone after a goal is cleared is taken back off Claude
  Code's input if it does not show there, and no longer leaves "Message not submitted" or a locked
  box; it waits for a handover and for a full context like a reminder, and a tab whose notice can
  no longer go alone may sleep again. A background shell left from an earlier Claude Code process no
  longer holds the goal for ten minutes after every turn, and a record written while a reminder is
  being typed no longer pauses the goal.
- **A goal no longer spends a reminder** when a slash command (`/model`, `/effort`) was typed
  while the reminder's turn ran, or when two deliveries came before Switch read its status.

- **A very short terminal no longer reads as an empty prompt.** When every row above Claude Code's
  input box has text, Chat holds its sends and Stop and asks you to make the terminal taller: the
  "Recently blocked" list's footer could be cut there, where Chat's Enter would approve a call.
- **A see-through terminal no longer shows boxes.** Dim grey text that Claude Code draws on its own background ("Shell cwd was reset...", the submitted prompt) kept its background nearly opaque and showed as a block; the toolkit now keeps one even backdrop and lifts the text's lightness instead (toolkit pin 4969c96). Not seen on a real screen yet.
- **Pasting formatted text keeps its structure.** Text copied from a web page, Word or another app
  with headings, lists, bold, links, code or tables is pasted into Chat's message box as Markdown.
  Plain text, pictures and files paste as before.

- **Send reads "Queue" while a turn runs.** The button is a small labelled pill then (a message sent
  during a turn waits in Claude Code's queue); it does the same as before.

- **Long lines in Chat's edit diffs wrap.** A line wider than the column continues on the next
  rows under its text, keeping the green or red background and without a line number; a long word
  or address breaks anywhere. Selecting and Copy still give the original lines.

- **Chat's panel has the Session view's tabs.** Tasks, Agents, Shells, Files and Outputs, each with
  its count, replace the stacked sections; the Session view's Files page shows the lines added and
  removed as Chat did, and its Files and Outputs tabs have counts too.
- **MCP tasks are listed with the agents.** Server-side tasks such as OpenCode jobs moved from
  Shells to Agents (and Chat's Background section lists them after the agents). An OpenCode job's
  row has **Output**, which opens the job in the Workers tab, where its output streams.
- **A handover that continues in its tab no longer stops on a question to read its file.** The
  handover is pasted whole (up to 100,000 characters, up from 15,000), so the new session does not
  have to read the saved file, which Claude Code asked permission for and the new session waited on.
- **A handover no longer leaves an empty session after `/clear`.** If the handover cannot be sent in
  time, Switch tries once more; if that fails too, the handover waits in the message box for one
  Send instead of leaving the cleared session empty. The notice says so.
- **A cleared goal no longer leaves Claude writing GOAL STATUS lines.** The notice that the goal is
  over waited for your next Chat message, so turns Claude started by itself (a background task's
  report) kept ending with WAITING, BLOCKED or MET. Now it goes alone as soon as the session rests,
  once. A met goal still tells Claude with your next message.
- **Ultracode in the effort menu.** Switched on, each message you send from Chat ends with the
  keyword "ultracode", so Claude Code runs it as a workflow; the effort label turns the accent colour
  while it is on. Per tab, not saved; commands, shell lines and Switch's own messages never get it.
- Windows notices name the session in their title; the app's name is only the notice's label.
- A message's time in Chat is drawn in the same muted colour as its buttons, so it no longer
  stands out.
- Agent cards show only the first line of the agent's last call, cut at 140 characters; a whole
  shell script no longer fills the card. The agent's transcript has the call in full.
- A tab's "waiting for you" and "in progress" marks are one badge on its colour dot instead of two
  loose dots above it.
- Every handover start is noted in `handover-starts.log` beside `config.json`: how it started
  (automatic, Make in the dialog, the command line, or the plugin's skill and Chat's Handover chip from
  Claude Code), the session, the context against its window and threshold, and whether the turn
  had ended; nothing of the conversation. A handover that started too early can now be traced to
  what started it.

## 0.1.10 (2026-11-30)

- **A slash command can take attached files.** In Chat, a skill, plugin or custom command with files
  or pasted pictures attached now runs with their paths after your text (`/cmd args path`); a
  pasted picture is saved as a temporary PNG first. Commands of Claude Code's own that take free
  text (`/btw`, `/goal`, `/plan`, `/compact`, `/init`, `/recap`, `/insights`, `/bug`, `/feedback`,
  `/ultraplan`) accept them too; the others (`/rename`, `/model`, `/clear` and so on) still refuse
  attachments, now with the command's name in the message. Shell lines and plain messages are
  unchanged.
- **Text is drawn with DirectWrite on Windows**, from the shared toolkit's new pin (7613c96). To go
  back to the old drawing, start Switch with `MDSHARED_DIRECTWRITE=0`. The pin also brings a
  multi-line text area, popup pointer routing and fixes to the toolkit's engine and manifest
  environment checks. Alt+Tab ends split-terminal selections, divider and conversation-scrollbar
  drags, and pending button presses; the command palette supports the full text edit menu and mouse
  selection; replacing a question card releases its answer field's drag. `getrandom` is 0.4.3, and
  the repository's guide to the toolkit is in `CLAUDE.md` and `AGENTS.md`.
- **An in-place handover no longer stops with `/clear` typed and never entered.** Started from the
  skill `/switch-handover:switch-compact` typed in the terminal drawer of a tab that already showed
  Chat, the keyboard stayed in the drawer, where Chat writes nothing, so the line sat on Claude
  Code's input.
  - A handover now takes the keyboard from the drawer when it starts, and waits (naming the reason
    at its deadline) if you put it back before `/clear` is typed.
  - A `/clear` that was typed and is not entered within 20 seconds, for any reason, stops the
    handover and names the saved file. Switch takes back only its own exact line, and leaves
    keyboard focus where you put it. Switching Chat off after `/clear` was typed still lets the
    gate finish the command.
  - A handover that ends because its tab was closed is kept like a stopped one, no longer marked
    for a next start that does not come while the window runs.
- **Handovers are bound to the verified session.** A new Claude tab must appear in Sessions before
  a handover moves the pin or deletes the original; a terminal that starts but never writes a
  Claude transcript leaves the original alone. An in-place handover follows only after Switch
  enters its own `/clear`, stops if the tab changes session again, leaves a draft of spaces alone
  and waits for the main composer before pasting; a cancelled paste cannot send itself later.
- **A handover keeps its summary.** Closing a handover tab keeps a current automatic summary (and,
  if the folder is busy, retries the save on window exit), and rolls back its unfinished link
  without removing a pin or name you just set, or other session marks. Rewriting a handover keeps
  the previous copy until the replacement is saved, pending handover files survive revision
  cleanup, and a finished handover (or an automatic one about to clear a tab) is marked for
  recovery before it is published. The `[cut]` note at the end of a long field no longer makes an
  otherwise empty summary usable. Two sessions waiting on half-written transcript records no longer
  make each other wait over and over, and time spent verifying the tab no longer uses up the wait.
- **Claude stops writing `GOAL STATUS` after the goal is over.** The reminder now asks for the
  status line in its own reply only. When a goal ends (Claude said MET, or you cleared it), Switch
  tells Claude once, in front of your next message and never as a message of its own, that the goal
  is over and the line is no longer wanted. The notice goes with a message in the same session,
  also one with files attached, and counts only when Enter succeeds. A status line in a later reply
  starts and shows nothing.
- **A goal waits for all background work.** Jobs count even when the launch is older than the
  visible chat, a shell without an output path counts, and an agent's interim waiting report is not
  its end. After ten minutes the goal pauses (also for a shell that still runs; Resume checks again
  before anything is typed), and a shell that appears after the reminder was pasted withholds its
  Enter. A delayed report about an earlier agent run no longer releases a handover waiting for the
  revived run, and a foreground command printing a sample launch notice no longer delays handover
  when its structured result confirms no background task. A goal's status must be the plain last
  line of the reminder's own answer, and a handover can wait safely for its first reply.
- **Chat checks where its next key will go**, also after a paste. **Send now** needs a readable
  empty input; a clipped permission prompt, a Rewind choice, an agent's input or a selected queued
  message no longer takes the keys meant for a message, and multiline drafts can contain terminal
  marks and borders without losing their Enter. Time behind a dialog before sending a message no
  longer extends the wait for Claude Code to echo it. In Recently blocked, Chat waits when the tab
  header has focus, the marks disagree with the footer, or Ctrl+C hides what Esc will do; a command
  with hidden lines cannot be marked from the card.
- **Chat cards stay tied to what they show.** Holding Stop across a turn change no longer stops the
  next turn, and a click or Esc on a permission card cannot answer the request that replaces it.
  Fast scrolling cannot skip unread rows, a short window can scroll to the choices and Open
  terminal, and a long permission choice wraps so you can read the full folder or command it would
  allow. The toolbar stays inside narrow columns, opening a file clears the old buttons, two
  identical queued messages stay separate until both appear in the transcript, and drawing a
  queued message in a sliver of space no longer crashes. Copied code keeps its original text,
  including indented fences and zero-width characters; headings and code headers are measured
  once; invalid patch line numbers fall back to the edit summary.
- **Messages and the last reply.** Chat shows a quiet local time below each message that has a
  recorded time, before its buttons (today: hour and minute; older: the date too). The latest
  reply's Copy and Branch buttons stay available while the next prompt waits and show in full at
  the end of a long reply; they fit narrow columns, laying them out no longer rescans earlier turns
  for every message, Copy shows "Copied" for Markdown too, and a Branch press cannot carry into a
  different transcript.
- **Agents.** Chat's Background section shows the same agent cards as the terminal's Agents tab,
  running agents first and newest start first within each group. An agent whose transcript was
  written in the past two minutes shows as Running when there is no terminal-list entry or
  recorded ending; an unfinished tool call keeps its agent Running without that limit while the
  session's tab process is alive, and after the process exits an unrecorded ending shows as
  Unknown. Resuming a session no longer makes an old, unfinished call look like work the new
  process runs, and a click on an agent card works through an unrelated update and cannot open a
  card from a different session.
- **Search.** Session search handles punctuation after quoted phrases and either slash at the start
  of a path, no longer reads the `Ses` in `OSes` as a separate word (`HTTPServer` still matches
  "server"), and changing a chip no longer turns a literal `in:...` into an unintended folder
  filter. In conversations, chips show which fields pick sessions, and picking one makes a real
  filter even when the spaced form such as `name: code-review` was being searched as text. Empty
  filters and empty quotes show the same hint as an empty search box, and a folder filter such as
  `in: cornell` waits for a word before scanning transcripts. Conversation search treats `/` and
  `\` alike without changing the displayed excerpt, finds queued and pasted messages, keeps
  reading after a record it cannot decode within its limits, and highlights the visible part of
  long matches.
- **Crash safety.** Switch saves changed tabs and draft text before returning from typing or a tab
  click. Dismissing yesterday's tabs keeps today's, long pastes are no longer silently cut, and a
  draft survives an ended session, a busy message box, or another window with the same session
  open.
  - Closing a second window keeps its unsent work and leaves the owner's tabs and settings alone.
    A window that takes a crashed first window's place but cannot read the saved tabs tries three
    times, then behaves like a first window that could not read them: it writes nothing over the
    file, keeps its tabs in a file of its own, and takes the first window's rows in beside its own
    once it can read them. Damaged files are left for repair.
  - A crash during cleanup cannot bring back a dismissed offer. Older drafts can be recovered
    separately, tab files that ended windows left are offered also while the saved tabs cannot be
    read, and a crash during automatic reopening waits for a click next time instead of repeating
    the launch.
  - A draft is no longer lost when its row does not reopen (the session is gone, the question was
    cancelled, it runs elsewhere, a new session could not be started): the row stays saved until
    it reopens or you dismiss the offer, and the notice says so. Closing Switch no longer turns a
    session tab that was not verified at that moment into a new conversation row: its text is
    saved under its session, marked unverified, and reopens that session with the text.
  - An older draft of a session that is already open is added to that tab's box after a blank
    line, and a tab that opens without a message box keeps the draft as a new conversation. The
    first message an in-place handover has staged is no longer saved as the tab's draft, and a tab
    whose program ended stays in the saves made while the window runs for a minute only.
- **Settings stay the same in every account that shares them.** A further account used to get the
  first account's `mcpServers` once and never again, so an entry could lose a setting (an
  `opencode` entry lost `OPENCODE_TASKS`, and its jobs gave no notices). The user-scope list in
  `.claude.json` is now shared by server name, so changing one server no longer undoes another
  account's change to a different server; a new account with sharing off gets no servers, and
  project-scope servers and sign-in details stay with their account. Switch records what it is
  about to copy before writing account files, so a busy account can miss a sync and catch up later
  without putting everyone's old settings back; it checks Claude Code's lock and rereads its file
  before changing shared preferences, and losing the sync record stops sharing rather than treating
  stale files as new. Files with a byte-order mark also work for sign-in detection and Advanced
  settings, and a link to a file named `projects` no longer sets the memory folder.
- Chat treats Claude Code's dim "Press up to edit queued messages" hint as empty input, not as a
  draft or a suggestion; typing those same words still counts as text. The compatibility check
  accepts a plain `/context` result when the CLI writes no colours, and prepares the junction for
  the symlink permission check before starting Claude Code.

## 0.1.9 (2026-11-29)

- **A goal kept by Switch**, a softer stand-in for Claude Code's `/goal`: set one line per session
  from the tab's menu or the message box's right-click menu. After each turn of the main session
  Chat sends a short reminder to continue toward it, and the tab and Chat show "Goal · 2 of 5".
  - The reminder asks Claude to end its reply, when one applies, with a status line on its own as
    the very last line: `GOAL STATUS: MET`, `GOAL STATUS: BLOCKED - <why>` or `GOAL STATUS:
    WAITING - <what for>`. Only that last line is read, so instructions repeated back, recaps,
    lists and negations elsewhere in the reply never count, and MET counts only with nothing
    after it. It counts only from a turn a reminder for the goal's current wording started (or a
    handover's own first turn, when the handover named the goal in that wording), never from a
    turn you, a task notification or another session started, nor from a thought, and not when a
    tool call or anything else followed it. It is taken once the screen has rested for two
    seconds and nothing of the turn (a blocking Stop hook's feedback) followed it; if the screen
    never settles, the goal pauses after a minute and says why.
  - The goal stops after five reminders in a row (Settings › Chat) or fifteen in all across
    handovers, and when you send a message or press Stop. WAITING holds reminders until a turn
    starts on its own and counts toward the total, not the streak. A Stop hook that stopped
    Claude pauses the goal with the hook's reason, shown as its own line in Chat.
  - All background work holds the reminders: MCP tasks, workflows, background agents (also those
    the terminal's list does not show) and shells, including a command Claude Code moved to the
    background itself and PowerShell ones (also listed in the Details panel). Work started
    since Claude Code attached to the session counts; older work, such as a task from before a
    `/resume` that never reported, does not. A task that has held the goal for ten minutes
    pauses it, each on its own clock; Resume skips the tasks it timed out on. A still-running
    subagent also pauses it after ten minutes, and a running background shell holds a reminder
    for up to ten minutes, then the reminder goes when the send gate allows it.
  - A turn Claude Code starts by itself (a wake-up it scheduled, a continuation after a usage
    limit) is never read as the reminder's answer: it wakes a waiting goal, and its end lets the
    next reminder go. A reminder Claude Code took as a queued message into another turn is sent
    once more instead of pausing the goal.
  - The goal never interrupts a question, permission card, draft or handover, follows the session
    through Switch's handover, and comes back paused after a restart.
- Chat sends at an idle prompt whose last tool call was cut off, as in a tab restored after the
  app closed while a command was running; it no longer stops with "Claude Code may be waiting
  for your answer in the terminal". A command, a message of several lines or one with a picture
  goes there too, also when the screen is caught half drawn between the paste and Enter. A
  permission prompt, a question, a menu or the "Recently blocked" list still stops Chat, as does
  any screen that does not show Claude Code's input box. In the first moment after Chat first
  sees such a call, a message or command waits instead of going at once.
- Sessions search no longer matches letters scattered through a long prompt or title, so a word
  that no session is about finds nothing. Prompts, titles and paths match whole words or word
  starts; names, folders, branches and topics also match runs of letters. Every word must match,
  and `"a phrase"` matches as written. Results rank the exact name or title first, then words in
  the name or title, then the folder, then the prompt, newest first among equals. The quick
  switcher uses the same search.
  - Words that start with punctuation or are an emoji (`.env`, `#42`, `--resume`) match as
    written; `~/.claude` or `./src` finds the path; `c++` no longer finds every word starting with
    "c"; "server" finds "HTTPServer", while "fs" does not find "PDFs"; "istanbul" finds
    "İstanbul". Quotes and brackets around a word and a full stop or comma after it are ignored.
  - Filters `title:`, `name:`, `folder:` (or `in:`), `prompt:` and `branch:` combine with plain
    words, also with a space after the colon (`title: turkish`); the search box's tooltip lists
    them. A filter with nothing typed after it yet shows the list as an empty search does.
  - A row of chips (All, Title, Name, Folder, Prompt, Branch) limits the words to one field.
    Typing a prefix lights its chip and picking a chip rewrites the prefixes, mixed ones too.
    Alt+Left and Alt+Right switch chips from the search box; All clears every prefix.
  - When the search finds nothing, **Search in conversations** (or Enter) looks for the same text
    in prompts and replies. **In conversations** (Ctrl+Shift+F) takes `title:`, `name:`,
    `folder:` (or `in:`) and `branch:` to choose which sessions to search, and has the same
    chips without Prompt. `in:cornell caustica` looks for "caustica" only in sessions in a
    "cornell" folder; `name: code-review` alone looks for "code-review". When you switch from the
    list, a folder filter carries over; other chips and filters turn back into plain words.
- The `/rename` after an in-place handover is never left on the input.
  - It waits for the handover's own first turn to close (a completed turn, Esc, or an API error
    such as a usage limit), or else 30 seconds of an idle input. The `/clear` record at the head
    of the new session is not that first message.
  - Switch enters a late exact echo, or takes back only its own line and retries, even with
    background agents visible. A name too long for one input row is read as Claude Code wraps
    it, and what is left of it after a take-back that clears one row is taken back too. A
    rename left on the input is said in Chat with what to do, until the input no longer shows it,
    also when a key in the terminal ends the take-back. A name that could not be read back
    (combining marks, emoji variants, skin tones or flags; across rows, repeated or unusual spaces
    or a part without spaces wider than a row) is not typed.
- Chat holds **Recently blocked** at any width: even with the CLI input box and agent list below
  it (or a notification between), with its top scrolled off, or on a narrow terminal where
  Claude Code wraps its footer mid-hint, also while a call cannot be marked there. An answer that
  quotes the dialog's footer under an earlier prompt or in Claude's reply no longer blocks Chat,
  and a footer-like line Chat cannot place holds sends with a notice of its own.
  - It is also held in the states Claude Code draws differently: with the keys on its tab row, for
    the moment after one Ctrl+C, on another tab of the dialog while marks wait there for Esc, with
    more calls than fit, with a long command, and with a footer in words Chat does not know.
  - Stop and Chat's Escape shortcut cannot apply approval marks, and refuse with a reason while a
    footer offering to apply them (or the line "Esc will approve …") is on screen, even wrapped or
    quoted; use the explicitly labelled button. Question and permission cards press no key while
    such a footer is where the list's would be. The goal proposal's card keeps its choices, and
    blocked calls are never offered as plain choices.
- **Handovers** are safer.
  - They retry unreadable parts and merges once, allow honest `unknown` fields along the way, and
    stop before saving or continuing if the final summary is empty. A summary with only one
    usable field says so, and one whose fields only say there is nothing ("None", "Nothing
    yet.", "No open items.", "(none)", a dash) counts as empty and is not handed over; a field
    the model answers as a list is kept. A summary followed by a quoted partial object keeps the
    fuller answer, and stray control characters no longer fail a finished summary.
  - An in-place handover no longer runs out of time while Switch cannot act: a minimized window
    or an open dialog, or (after `/clear`) the tab being behind another, no longer counts against
    its deadlines, nor does it for the automatic Yes for the handover's Read. Text Switch typed
    is no longer given up on after five seconds in those cases either.
  - A handover waiting after `/clear` for its tab to be shown says so (a bar, a mark on the tab,
    a tray notice). Handovers in several tabs go one at a time. Closing a tab or the window says
    what becomes of a handover still continuing there. No handover is lost after `/clear`: Switch
    waits for a record still being written, and a session check that cannot be read once is
    tried again a second later.
  - A handover counts as sent only when Switch has entered that very message; cancelling the
    queued handover and emptying the box no longer marks the old session handed over (or deletes
    it). If the handover's Enter could not be written, Press Enter finishes that handover and it
    is never pasted a second time; a cancelled send stops at once and says so. A handover with
    Windows line breaks is sent after `/clear`, and a notice left in the message box no longer
    holds the next handover until its deadline.
  - A handover's `/clear` still in flight when the handover stops, or when you have typed or left
    something in the box, is taken back, never entered; one not taken after its Enter stops the
    handover at once, and the handover goes only into the session `/clear` started. A `/clear`
    you type is never held by it. One whose Enter could not be written is taken back off the
    input (or you are told it is still there, or that it may have run), and typing in the
    terminal while it waits stops the handover with that reason.
  - Long in-place handovers can give the one-time Yes on Claude Code's two-choice Read prompt for
    the exact saved Windows path, even when the path is very long or Claude Code records `/clear`
    before the first message.
  - A handover that continues in the same tab links the new session to the old one, and queues
    its `/rename`, as soon as the tab follows Claude Code to the new session; a pending
    `/rename` is saved with the tab and sent again after reopening. A handover that stops leaves
    the links as they were. It stays marked as not opened until its first message is taken, so a
    crash in between offers it again at the next start, and one that another Switch window still
    has is not offered a second time. A written handover is saved as soon as it arrives and
    shows under the session's **Handovers…** at once; ✕ deletes that copy, and after a crash it
    waits in the Sessions column with **Review** and ✕. Nothing is opened or sent by itself.
- **Automatic handover** waits for background agents, shells, MCP tasks, workflows and other
  asynchronously launched tasks, also work launched before a `/clear` (or `/resume`) in the same
  tab that still reports into the new session. The tab says why it is waiting, and Switch offers a
  manual handover after two minutes without dropping the automatic one when the work finishes. It
  tracks resumed agents, automatic shell moves and confirmed task stops, and checks only new
  records since the current terminal attachment. Earlier transcripts are read once and their files
  closed; work from one that cannot be read keeps later sessions of that process unverified.
  - Retrying because the session changed before `/clear` leaves no unused saved revisions; such
    retries stop after two for a session, then Switch asks. A tab whose identity is being
    rechecked waits instead of retrying.
  - One that cannot go on keeps its summary as a saved handover (and names it) while the session
    is unchanged. Bookkeeping Claude Code writes while idle no longer counts as a change, but a
    transcript seen shorter or rewritten at the same size does.
- A **pinned original** can be deleted by the handover dialog's delete box, and the pin moves to
  the new session once the handover has succeeded (the old one is unpinned, deleted or not). A
  failed or stopped handover changes no pin and deletes nothing. Into OpenCode a pinned original
  is kept. A pin set or removed in another window just before counts, a new session you pinned
  yourself keeps its pin, and a new tab that fails to start leaves no trace of the session in
  `marks.json`.
- **Crash safety.** Switch keeps the saved terminal tabs and the window's place and size up to
  date while it runs, not only when it closes. After a frozen PC or a crash it reopens the tabs
  you had open, not those of the run before. A save happens shortly after something changes and
  writes only when something did; the writing happens beside the window, so a slow disk does not
  make it stutter. A second window never replaces the first window's tabs and does not write
  `window.ini` while it runs; if another window replaced the saved tabs, an info bar says this
  one no longer saves its own, with a button to save them anyway. A failed save is tried again
  less and less often and reported again after it once worked.
  - Chat's message box keeps what you typed, and the files attached to it, with the saved tabs.
    A reopened tab gets its draft back in the box, never sent by itself, and a message that was
    waiting to be sent comes back as a draft. Files that are gone are left out and a very long
    draft is shortened or left out. A new conversation whose first message you were still
    writing comes back as a new session in the same folder with the draft in the box.
  - Tabs whose program has just ended (when Windows shuts down, OpenCode tabs, tabs just after
    `/clear`) stay saved. After `/clear` or `/fork` a tab stays saved as its last conversation
    until the new one exists. A second window keeps its tabs in a file of its own, so they are
    not lost when the PC freezes or Switch crashes; the next start offers them together with the
    first window's. Closing a second window normally still does not keep its tabs. A second
    window whose first window crashed takes its place within about 10 seconds; one closed within
    seconds of that crash keeps the first window's tabs beside its own.
  - An offer to reopen tabs that you did not answer is kept, with the tabs of a first window
    that crashed while a second one took its place, until you reopen or dismiss them. It does not
    grow when you keep ignoring it: a tab is offered once however often it was saved, a session
    that no longer exists leaves the offer, and a tab passed over in three runs is not offered
    again. The tabs open when Switch last ended are always all offered.
  - If the saved tabs cannot be read at the start (another program holds the file), Switch tries
    again by itself, never writes over them, and shows a lasting bar with **Try again**. A close
    that failed to save no longer stops the saving for the rest of the run. The window's size is
    saved after a resize alone, a save is flushed to disk so a power cut right after it does not
    bring the older file back, and temporary files a crash left in Switch's own folder (older than
    ten minutes) are removed. A branch made on a drive without hard links can no longer leave a
    half-written transcript behind.
  - Folded folders in the Sessions list and the Chat drawer's height are remembered between runs.
- Further accounts no longer ask before every memory write. Claude Code asked because their
  `projects` folder is a link to the first account's. Switch now tells Claude Code, when it starts
  a session for such an account, that the memory is in the first account's folder, so Claude Code
  writes without asking. Sessions already open ask until they are started again.
  - This uses a Claude Code variable that is not documented (`CLAUDE_CODE_REMOTE_MEMORY_DIR`). The
    CLI compatibility run now checks that a memory write still goes through without a prompt.
  - Subagents that keep memory for the user share the first account's `agent-memory` folder too.
  - An account with a `projects` folder of its own, and the first account, are started as before.
    Switch adds nothing to `permissions.additionalDirectories`; one you added by hand is no longer
    needed, and Switch leaves it.
- Settings shared between accounts are safer.
  - A missing or empty `settings.json` in a sharing account, the master's included, is filled with
    the shared settings; it can no longer replace every account's settings with almost nothing.
    A file from an account that had none at the last sync, such as one Claude Code just made, no
    longer replaces the shared settings.
  - Saving on the Claude Code page, and on its Advanced page, first brings in another account's
    unsynced change instead of overwriting it, and says so. It waits while another account's
    settings cannot be read; a read-only file in some other account no longer stops the save, and
    the accounts it did not reach are named.
  - An account whose settings could not be written, such as a read-only file, gets them at the
    next sync; before, its old settings came back to every account and undid the change. If you
    change a setting there meanwhile, both changes are kept, and where both changed the same
    setting that account's newer value stays.
  - A `settings.json` or `.claude.json` that starts with a byte-order mark is shared, and keeps
    its mark.
- Chat shows a permission request taller than the terminal, such as creating a memory file, as a
  card; before, it said "Answer the permission question in the terminal." While the terminal is
  hidden, Chat gives it room to draw the whole request, then checks every row as usual. Claude
  Code's "This will modify … via a symlink" warning is highlighted in the card.

## 0.1.8 (2026-11-29)

- **Load earlier** in Chat, the Session view, and subagent conversations loads a page of visible
  history instead of a single file chunk.
- Chat and the Session view show messages from other Claude Code sessions, Monitor events, and
  task notifications as small expandable lines, not as messages you typed.
- Chat keeps incoming replies visible and removes rewound turns even when the next turn starts
  with a delivery rather than a message you typed. If an incoming delivery races a message you
  typed that has no reply or other linked record, both stay visible.
- Chat and the Session view show a finished background agent's report once, as a task
  notification. Messages from other sessions no longer show Claude Code's boilerplate about
  artifacts.
- When an agent's message starts a turn, Chat and the Session view show it with the agent's name
  if available. Finished reports can show more text and say when the rest was cut.
- Chat and the Session view: Copy message gives the original Markdown, as does Chat's message
  Copy button. Copying a selection still gives plain text.
- Chat: Shift+Enter continues numbered and bulleted lists. Press it on an empty item to end
  the list. Fenced code and lines that start with a year are left alone.
- Chat: paste several pictures into one message. Each has its own removable thumbnail, and they
  reach Claude Code in the order you pasted them. Large screenshots, including dual-4K captures,
  take less draft space.
- Chat preserves clipboard contents such as Office metafiles when sending pictures. If only part
  can be saved, Chat asks before replacing it and puts back what it could save.
- Chat restores the clipboard even if you close the sending tab while a picture is on its way.
- Chat prepares large pasted pictures in the background and limits how much picture data drafts
  can keep across all tabs.
- Chat keeps a picture send queued if Claude Code redraws its input while the picture is being
  prepared. A failed picture job no longer disables later pastes or sends.
- Queued picture sends keep their send mode while waiting for the clipboard. If a picture worker
  exits, attachments it couldn’t process report an error instead of staying on Loading.
- Auto Handover uses the account’s compaction window for the current model, including settings
  named by a model alias, unless a window is set in the environment. A missing long-context suffix
  does not shorten a configured window. Claude Code’s long-context opt-out caps the window at
  200K unless the session has already grown past that cap.
- Long handovers in the same tab can approve a one-time Read of their saved file only when it
  matches the transcript’s lone pending call. Wrapped permission-card paths are matched without
  trusting stale wrap flags or inferring spaces. A user answer takes priority, and Chat shows
  Claude Code’s outside-read question as a permission card in auto mode too.
- Session names reach Claude Code after an in-place handover even in a background tab or in
  terminal view. The tab says why a rename is waiting. Switch yields to terminal typing and can
  take back and retry a rename without touching unrelated Chat drafts or notices. Take-back stops
  after a bounded number of attempts; a warning clears after the next turn without keeping an idle
  hidden tab polling indefinitely.
- Chat: the Compact chip sends `/switch-handover:switch-compact` to Claude Code. You can still
  choose `/compact` in Settings.
- Handovers: “When the context reaches” now offers 40% without editing the config file.
- Chat shows the tabs, current question and final answer review even when Claude Code hasn't
  written the form to the transcript. Answer from the card without opening the terminal.
- Chat distinguishes a question from a permission request when it asks you to answer in the terminal.
- If Claude's latest reply is still missing from the transcript while a card waits, Chat shows
  a plain-text excerpt above the card and removes it when the transcript catches up.
- Chat keeps question forms usable when the terminal wraps their key hints. If a form cannot
  be read, Chat shows the terminal card. Reply excerpts skip CLI status messages and don't
  reappear after a redraw once their transcript text is present.
- Esc still cancels a single question when its key hints wrap. New screen text is not hidden
  just because it starts like an earlier reply.

## 0.1.7 (2026-11-28)

- Plugin: `/switch-handover:switch-compact` reports Claude Switch's result again when Claude runs it
  in PowerShell. Claude Switch is a windowed program, so PowerShell did not wait for it: the command
  showed no result line and no exit code although the handover had started. The skill now pipes the
  call, which makes PowerShell wait and read both.

- Chat: with a subagent's conversation open, the message box talks to that agent: its edge and
  placeholder take the agent's colour and name ("Message general-purpose…"), and Send picks the
  agent in the list under Claude Code's input and types the message there, each key only once the
  screen shows the one before worked. ‹ Back returns the box, and Claude Code, to the main session.
  An agent that ended or is not listed running gets no message: the box says so instead of
  sending to the main session.

- Chat and the Session view: subagents are told apart in plain words wherever they show (Details ›
  Background, a subagent's conversation header, the Agents page): Running, Finished, or Stopped
  (Interrupted, Failed). Before, an agent Claude Code had not marked showed `?` even when it was
  done, and a running one never showed as running. The end is read from the agent's
  notification, its call's result, the mark beside its transcript or its transcript's last
  record; running and stopped from the terminal's agent list. `?` is left only when nothing tells,
  and its tooltip says why.

- Chat: Stop no longer writes Esc while Claude Code shows a subagent (there Esc may stop the
  agent, not the turn) or while its agent list has the keys; the box says to go ‹ Back first.
  Stop agent is not offered while a subagent is shown either.
- Chat: a message for the main session waits while the agent list under Claude Code's input has
  the keys (a pick that stopped, ↓ typed in the terminal) or while Claude Code shows a subagent by
  any sign, instead of being typed where Enter would go to the list or the agent. A pick that
  stops with the list open says so.
- Chat: a message to a subagent waits while another message or command is on its way, and goes
  straight into the shown agent only when the list's filled row is that agent (not another of the
  same type); keys typed in the terminal make Chat forget which agent it picked.
- Chat: ‹ Back also brings Claude Code back to the main session after a message to a subagent
  stopped right after the pick, with the agent list still holding the keys on that agent (it
  moves up to main instead of waiting for an input that never gets the keys back).
- Chat: a question whose options have previews (mock-ups, code) shows the preview of the option
  under the pointer, or the one ↑ and ↓ move to, in the terminal's font, cell grid and colours:
  beside the choices in a wide card, under them in a narrow one, as tall as the tallest preview up
  to 16 rows, scrolling with the wheel when longer. A drag selects in it; Ctrl+C or Copy copies
  plain text. The previews come from the question's call in the transcript when Claude Code has
  written it there (it does not always while the question waits); otherwise the card is read from
  the screen, now including a question with previews (the box beside the choices is left out), and
  shows its choices without previews. Such a question offers no typed answer in Claude Code, so
  its card has no text field.
- Chat: a form of several questions (or a multi-select one) built from the question's call shows
  its tabs, as the terminal does ("Layout · Extras · Names · Submit"): a tick on each answered
  question, a dot on the one the terminal shows, and a click turns the page. After the last
  question comes the Submit step in the card, with every answer and **Submit answers**; Chat then
  drives Claude Code's form as before, one checked key at a time.
- Chat: a question with previews that shows on the card read from the screen (Claude Code had not
  written its call to the transcript yet) can be answered from that card: a click no longer
  stops at "The prompt changed in the terminal".
- Chat: "Chat about this" on a question with previews is chosen from Chat as well: Claude Code
  keeps the last option marked while it is highlighted, which Chat read as no highlight at all.
- Chat: a question whose option has `"preview": null` gets its card (it was left to the terminal).
- Chat: Ctrl+C no longer copies an old selection in a question's preview after you clicked
  elsewhere; Enter on a form's Submit step submits, as its button does.
- Chat: the rewind card's choices no longer touch the lines above them that say what they do.
- Chat: the message box is quieter, as in the desktop app: no shadow in a dark theme (a faint one in a
  light theme), an edge only just lighter than the box, and focus firms it only a little.
- Chat: the Compact chip runs Switch's handover by default (labelled "Handover"; the same dialog
  as "Compact and open…", continuing in place where it can). Settings › Chat › "Compact chip runs"
  switches it back to Claude Code's `/compact` (labelled "/compact").
- Chat and the Session view: the picture viewer goes to the conversation's previous and next
  picture with buttons on its sides (shown where there is one, quiet until pointed at) or the Left
  and Right arrow keys, and says where you are ("2 of 5"; left out in a window too narrow for it
  beside the buttons). Each picture still loads only when shown, and one that cannot be shown
  says why while the arrows go on.
- Chat: when Claude Code may be waiting in the terminal, the bell rang, a permission prompt Chat
  cannot read whole is left with its drawer closed, or a send is refused because Chat cannot read
  the screen, the part of the terminal screen that matters shows as a card above the message box:
  from the call that waits down to the input, in the terminal's font and colours, following the
  screen while it stays. **Answer in terminal** opens the drawer with the keyboard, and the
  drawer closes again by itself once the wait is over, unless you resized it or typed in Chat
  meanwhile; **Dismiss** hides it until the next time. It goes once Chat can read the screen again. Chat still types
  nothing into such a screen, and the drawer no longer opens by itself for these waits.
- Chat and the Session view: what a command printed (`/context`, `/mcp`, `/cost`, shell mode) is
  drawn as the terminal draws it, from the colour codes Claude Code recorded: the terminal's font,
  cell grid and theme colours, so `/context`'s grid and the columns beside it line up and keep
  their colours. Lines wider than the box wrap; selection and Copy give plain text. Other escape
  sequences in the output are dropped, so it cannot move or clear what is shown.
- Chat and the Session view: after a rewind, the turns it replaced are no longer shown once the
  next message is written; the conversation follows the active branch of the transcript.
- Chat and the Session view: after a rewind, the Agents and Shells pages leave out what the
  replaced turns did once the next message is written, as the conversation does; an agent or
  background shell started there that is still running stays listed.
- Chat and the Session view: tasks made in a turn a rewind replaced stay on the Tasks page, marked
  "from a rewound turn", as Claude Code keeps them in its own task list.
- Chat and the Session view: a file changed in a turn a rewind replaced stays in the Files list,
  marked "from a rewound turn": restoring only the conversation leaves the change on disk.
- Chat: after a handover, `/rename` could stay typed on Claude Code's input without Enter (typed
  just before a permission prompt took the screen) and every later message waited behind it
  without a word. The rename now goes only once Chat has read the new session's first prompt, and
  every command Chat types on its own (a rename, a handover's `/clear`, the Compact, Clear and
  model buttons) is followed until Claude Code took it: one that was not entered is taken off the
  input again (only when the input shows exactly that line, never your own text), a rename is
  typed again up to three times, and the box says what happened.
- Chat: a slash command after `/model` is no longer refused with "A turn is running (the screen
  reads idle)" when the turn before it ended without an `end_turn` record.
- Chat: background agents listed under the input (their timers redraw every second) no longer
  keep the screen from reading quiet, so commands and messages go instead of being refused.
- Chat: the "Review your answers" step of a question shows as a card when blank rows and the
  input's rule are drawn under it, instead of sending you to the terminal. A menu's highlighted
  choice (`❯ 1. Yes`) is no longer taken for the input's mark.
- Chat: a message that is a numbered list ("1. …", "2. …") no longer shows as a question card
  that blocks sending. What is in Claude Code's input box, under it or in the conversation above
  it is never read as a menu, question or dialog.
- Chat: when Claude Code moves a tab's conversation to a new session after `/fork` and says so in
  the transcript it leaves, Chat follows it instead of staying on the old conversation; the
  conversation shows there once its transcript is written with the next message.
- Chat: shell mode turned on with no command yet counts as a draft, so a handover continued in
  place waits for it instead of being sent as a shell command after `/clear`; a draft that starts
  with `!` shows as shell mode before it goes; a long shell command that wraps is entered.
- Chat: a one-character message (or a short number) sent while a call is pending waits for the
  call, as a prompt drawn the same instant could take it as its answer; a message held in the
  first moment of a call joins Claude Code's queue once the call runs; queued bubbles go when the
  program ends, and only a prompt with the same text takes one off.

- Chat: a multi-select question read from the screen shows Claude Code's ticked boxes as the
  card's own ticks instead of "[√]" in the label, and no longer repeats each label under it; the
  list of blocked calls marks the call its buttons act on with a bar, not a tick; a rewind on its
  way says "Rewinding in Claude Code…"; a card too tall for a short window says "Scroll for the
  choices" while they are below.
- Chat: the count of permissions denied in the current turn stays in view, on a line over another
  card that holds the card's place (a question or a permission prompt), instead of disappearing
  until that card is gone.
- Chat: `!` typed into the empty message box turns it to Claude Code's shell mode, as in the
  terminal: the command goes as `!command` and runs in Claude Code's shell (Backspace in the empty
  box leaves the mode). Enter goes only once Claude Code's input shows the command in shell mode,
  which is not recorded from a real session yet.
- Chat: while a command runs, a slash command or "Send anyway" is refused with "a turn is
  running" instead of "Claude Code may be waiting for your answer in the terminal", which it was
  not: the screen shows the turn working over an empty input.
- Chat: messages sent while Claude works wait in Claude Code's queue, and Chat now shows each as a
  quiet bubble at the end of the conversation ("Queued — waiting for its turn"), in the order sent,
  until Claude Code hands it in. **Send now** under them uses Claude Code's own key for its queue
  (Ctrl+X Ctrl+S): every queued message goes to the running turn at once, without stopping it. A
  message sent while a command runs now goes into that queue too, instead of waiting in the box
  for the turn to end.
- Chat: a card taller than its room (a long command in a short window, or with the terminal
  drawer open) no longer cuts off its choices and foot: it lowers its choices, shortens the
  command (saying how many lines are left out) and the question, and scrolls what still does not
  fit, with Open terminal and Esc kept in view. Nothing outside a card takes a click meant for
  it.
- Chat: a question on a new session shows at the foot of the window, not in the greeting's place.
- Chat: a question longer than the card shows says so ("The rest of the question is in the
  terminal") instead of being cut silently.
- Chat: "Run in background" shows on the card when the command's own line is scrolled out of view.
- Chat: Stop keeps its own place beside Send while Claude works, so a click on Send never lands
  on Stop; Stop only stops the turn it was drawn for.
- Chat: Escape under a card does what its "Esc to …" button says; a key typed while a card waits
  says where typing goes.
- Chat: the task progress on the working line ("2 of 3") is not shown where the window is too
  narrow for the panel it opens.
- Chat: copied text no longer carries the invisible character kept above code blocks for their
  header, and the header no longer covers a selection at the code's top.
- Chat: the rewind, blocked-calls, background and denied-permissions cards are laid out like the
  other cards; Chat's side margin narrows to 12 px in a narrow window.

- Handover: Claude Code no longer asks in the terminal whether it may read the handover file. A
  new handover tab may read exactly that one file. A handover that continues in the same tab is
  pasted whole up to 15,000 characters, as before; a longer one is still read from its file, and
  Claude Code's question about it shows in Chat as a card with its choices, which answers it.
- Handover: the new session keeps the old one's name instead of adding " · continued" each time
  (which piled up as "… · continued · continued"); such endings from earlier handovers are
  removed. The old session is marked as handed over, so the list still tells the two apart.
- Terminal tabs: split a tab into up to four panes, side by side or stacked, with "Split right",
  "Split down", "Close pane" and "Next pane" in the tab's menu and the palette. A new pane starts a
  shell in the tab's folder; a click gives a pane the keyboard (it has a thin edge), the divider
  between two panes can be dragged, and each pane has its own size. Chat and the session view stay
  with the tab's own Claude pane, which closes last; closing the last pane closes the tab.
- Terminal tabs: find in the screen and the scrollback. Ctrl+Shift+F (while the terminal has the
  keyboard, as in Windows Terminal), "Find in terminal" in the palette or "Find…" in the tab's menu
  opens a bar at the top right of the terminal, also over Chat's terminal drawer. Matches are marked
  as you type, the current one in its own colour, with a count ("3 of 12"); Enter or ↑ goes to the
  match above, Shift+Enter or ↓ to the one below, Aa (Alt+C) matches case (off by default), Escape
  closes it. A match across a wrapped line is found.
- Terminal panes: "Close pane" on the tab's own (Claude) pane while other panes are open asks
  "Close the whole tab?" and closes the tab, instead of refusing; Chat never loses its terminal.
- Terminal panes: a selection belongs to the pane it was started in; dragging over another pane
  selects to the edge of its own, and moving to another pane clears it, so a tab shows one.
- Terminal find: whole word (Alt+W) and regular expression (Alt+R) toggles beside "Aa"; a pattern
  that does not compile says "Invalid pattern". The box takes mouse selection (drag, double and
  triple click) and its right-click menu (Cut, Copy, Paste, Select all) like the app's other fields.
- Terminal tabs: a split tab reopened with the saved tabs gets its panes back, in the same layout
  and sizes, each shell started again in the folder it was started in.
- Terminal find: a regular expression too large to build quickly (such as `\w{1000}`) is refused
  as "Pattern too large" instead of being built while you type.
- Terminal panes: reopening a split tab no longer waits on a pane folder on a network share that
  does not answer (the shell starts in the tab's folder after 300 ms), and a pane that does not come
  back is named in a notice with the reason; the other panes still come back.
- Sessions: the details show the selected session's conversation as Chat draws it (answers in
  Markdown, code blocks, tool rows that open), read-only, in a region that scrolls on its own and
  follows new messages; it replaces the short "Last messages" list. Earlier history loads on
  request.
- Workers tab: beside Sessions while the OpenCode bridge's job folder (`%TEMP%\opencode-agent`)
  exists, the bridge's jobs live: worker, model, folder, state, running time and last tool, with
  jobs whose server has exited shown as "Owner gone". The selected job's output streams from its
  event log. **Cancel job…** ends the job's worker and the processes it started, after a confirm,
  and only while that process is still the job's; otherwise it says why it did not.
- Settings › Claude Code › Advanced: the rest of Claude Code's `/config` (taken from 2.1.332), with a
  search box, a short line on what each does, a "default" mark and Reset to Claude Code's default.
  `settings.json` entries are saved in the master account and shared; `.claude.json` entries belong
  to the chosen account and are read-only while it runs Claude Code. A value changed elsewhere since
  the page read it is never overwritten. Entries Claude Code lists only in some contexts
  (fullscreen mode, an IDE connected, agent teams, a feature flag) say so on their row.
  `.claude.json` is changed only when no Claude Code can hold it (a desktop session of another
  account in the same folder, a session still starting, a program in one of the window's tabs,
  or a scan that could not read everything all count), never created, backed up first, and
  replaced only if its bytes are still those read; a lock Claude Code left behind is taken over.
  Saves and reads run in the background, and files keep the order of their keys.
- Settings › Claude Code › Status: for a chosen account, the installed Claude Code version, the
  sign-in method and account, the settings files in effect, user MCP servers and memory file, and
  stats from its prompt history (prompts, sessions, days active, folders) and the models of its
  newest sessions. Read from files only; plan usage links to the Usage page.
- Resume in the desktop app as a further account opens that account's desktop app (its own data
  folder) with the session; it used to go through Claude Code's `--desktop`, whose link Windows
  hands to the first account's desktop app.
- Resume in the desktop app as a further account is no longer refused when that account's CLI is
  not signed in: it opens the account's desktop app, which has its own sign-in.
- Resume in the desktop app says "Asked the desktop app to open … as <account>": the desktop app
  does not answer, so Switch no longer words it as done.
- Tools: `recorder compat` has a `fork` script that checks what `/fork` does to the live session
  record and the transcripts (a `live` op records both), and whether Chat reads the screen after
  it as an idle input.
- Tools: `recorder compat` has a `rewind-send` script: a rewind, then a prompt, checked against
  what Chat shows of the transcript.
- Tools: `recorder compat` has a `rewind-task` script (a task made in a turn that is then rewound)
  and a `taskfiles` op that copies what Claude Code keeps for a session's tasks; a script can set
  a variable for `claude` with `#: env NAME=value` (the task tools need one with some models).

## 0.1.6 (2026-11-28)

- Chat: a long message (pasted or typed) is shown as its text; Claude Code records it inside
  `<pasted_content>` tags, and Chat used to leave it out.
- Chat: a message into a running turn is no longer stopped when the turn records a tool call
  while Chat waits to see it on the input, and a long one-line message (which Claude Code shows
  as "[Pasted text #1]") goes too instead of waiting five seconds and staying on the input. Send
  now into an idle input (the turn ended while the message waited) is an ordinary send.
- Chat: "Rewind to here…" in the right-click menu is not offered over a subagent's transcript, and
  is refused there with a word; it would have rewound to a prompt of the agent's.
- Chat and the Session view: Claude Code's "[Request interrupted by user]" after an Esc is shown
  as a quiet "Interrupted" line, no longer as a message of yours; it starts no new turn, so Stop
  is not offered again for the turn you stopped, and it is not offered for Rewind or prompt recall.
- Chat: Branch is not offered where the copy would hold a tool call without its result.
- Chat: a message with a picture that Claude Code put back on its input after an early Stop is
  recognised (and Press Enter's check finds it): Claude Code shows the text right after the
  picture's marker, without the space Chat looked for.
- Tools: the Claude Code compatibility check (`tools/cli-compat.ps1`) also checks what Chat now
  relies on in Claude Code's files: messages sent while a turn runs (with a picture, one line, two
  lines, two in a row) and how the transcript and the rewind list show them, what Esc does with
  messages waiting in Claude Code's queue, thinking shown as updates, and that a branch's cut copy
  resumes under its new id, in print mode and in the terminal. Its picture step refuses to run
  when the clipboard holds more than plain text, and leaves the clipboard alone when something was
  copied during the run.
- Chat: the round "jump to latest" button no longer covers the last line of text while you are
  scrolled back; the text ends above it.
- Chat: buttons under your messages and under Claude's answer to each turn, shown while you point
  at the message and always under the newest answer: Copy (the message as shown), Rewind (the
  same as the right-click "Rewind to here…") under your own messages, and Branch, which starts a
  new session that continues from a copy of the conversation up to the end of that message's turn
  (with Claude's whole answer). Branch is offered once that turn has ended, and not in a
  subagent's transcript. The original session is not changed; a branch has no file backups, so
  it cannot rewind code changes made before its cut.
- Sessions: the search finds a session by its id: the whole id, its first eight characters or
  more, or a pasted line such as `claude --resume <id>` from a hand-over. It is listed first, under
  "Session id", also when it is hidden, archived or a worker's session (its row says Hidden or
  Archived, or its title is grey when the desktop app archived it). Other searches are as before.
- Chat: when the terminal opens for a question Chat cannot answer itself (Claude Code may be
  waiting, a permission prompt Chat cannot read whole, or a card's answer that could not go), the
  terminal takes the keyboard, so the answer can be typed at once; not while you are typing in the
  message box, the box or a card's field holds text, or text is selected in the conversation (so
  Ctrl+C copies it and never reaches Claude Code). "Open terminal" on a card already did so.
- Chat and the Session view: a drag after a double click selects on by whole words, and after
  a triple click by whole paragraphs, in the conversation; in the message box a drag after a
  double click goes by whole words. A drag after a double or triple click used to do nothing.
- Chat: Ctrl+C copies the text selected in the conversation when the message box has no
  selection of its own; it used to do nothing there.
- Chat: a message typed while Claude works (in Chat or in the terminal) is shown as your message
  where Claude Code handed it in; it used to be missing, with its picture.
- Chat: with thinking shown as updates, the text Claude writes there is shown as its answer, as
  the terminal shows it; it used to be folded away among the steps as a thought.
- Chat: Send while a turn runs types the message into Claude Code's input at once, as Send now
  does, when that input reads empty; Claude Code hands it to the running turn, and the box is free
  for the next message. When the input holds something, the message waits for the turn as before.
  The empty box then reads "Message Claude while it works…". Into a running turn (also with Send
  now) Enter goes only once Claude Code's input shows the message, so a prompt drawn meanwhile
  never gets it, and Stop stays available after such a message.
- Chat: after a Stop before any answer, the message Claude Code puts back on its input is taken
  back into the box also when other messages went in during that turn; other text left on the
  input after a Stop is said in the box's notice instead of holding the next message silently.

## 0.1.5 (2026-11-28)

- Chat: a new session before its first message shows a greeting in place of the grey "Waiting
  for messages" card: the mark, "What should Claude do in <folder>?", the folder and, when
  Claude Code's banner is on the terminal's screen, the model and plan it names. The message box
  is in the middle of the window with a few starts under it: your starred slash commands, else
  /init, /review and /resume, and "Paste a picture". A start fills the box; it sends nothing.
  The Details panel stays closed until there is something to show. With the first message the
  box goes to the foot of the window.
- Chat: a conversation that is still being read shows one quiet line, "Reading the
  conversation…", instead of the card.

- Chat: the Details panel is one scrolling list of sections in place of its five tabs.
  **Progress** is the task list with "2 of 3", a thin bar and a mark per task (done, current,
  waiting). **Background** has the agents, the background shells with their output and the MCP
  tasks, running ones first. **Changed files** lists each file with its lines added and removed;
  the name opens the file and the arrow lists its edits. **Outputs** is as before. A section with
  nothing in it is not shown, and each folds from its heading. Everything the tabs did is still
  there: full output, Stop…, jump to an edit, open an agent's transcript.
- Chat: the Details panel opens by itself when it has a first thing to show and is closed when
  it has nothing, until you open or close it yourself with Details; then it stays as you left it.
  While it is closed and Claude works, the task list's progress ("2 of 3") stands at the right
  end of the working line and opens the panel.

- Chat: a question of Claude's, a permission prompt and a Claude Code menu now stand where the
  message box is, in the same box, instead of in a card over it. The message box is not shown
  while such a card waits (nothing can be sent then anyway); a draft is kept and comes back with
  the box, and typing meanwhile no longer changes it. The line "Waiting for your answer" is gone:
  the card says it.
- Chat: these cards are laid out anew. A question has its own header as a small chip, the
  question in larger type, and the choices as one list, each with its number and its
  description. "Type something" is only the field ("Something else…", with a send arrow) and
  "Chat about this" only a button at the foot; both used to be listed as choices too. A form
  shows "1 of 2" with Back and Next, and Submit on the last question.
- Chat: a permission prompt's title is the prompt's own ("Bash command"), and the command is
  shown once, in a box; it used to be shown twice under two titles. The choices are the CLI's
  exact words with their numbers, with the field "No, and tell Claude what to do instead…" where
  the prompt offers it. An edit's lines are in the diff's colours.
- Chat: every such card has a × at the top (Esc, where the CLI offers it) and "Open terminal" at
  the foot. In a short window a card drops the descriptions, then lowers its rows, before it is
  cut. What a click does, and every check before a key is written, is as before.

- Chat and the Session view: a code block in an answer has a header with its language on the
  left and Copy on the right. The Copy button used to cover the language, so no block showed it.

- Chat and the Session view: a run of tool calls between two answers is one quiet line in words
  ("Ran a command, read 3 files, searched the code"), at the column's edge. A single call reads as
  itself ("Ran cargo test -p tiles"). The line opens into a timeline: an icon per kind of call,
  what it did, its target in the monospace font, the time it took, and the output of an opened
  step in a box. A failure is counted in the line in the warning colour ("· 1 failed"), without
  the coloured wash; a refused call still says who refused it. While a call runs the line names
  it ("Running cargo bench …"), and "Waiting to run …" while a card asks about it. A thought is a
  step of the run. Results of slash commands and of shell mode keep their open output.
- Chat and the Session view: a file edit is a row of its own with the path and the lines added
  (green) and removed (red). It opens into a diff with tinted lines; with line numbers and the
  lines around the change when Claude Code recorded them with the edit, else the changed lines
  alone. The green and red are the terminal theme's. A long line is cut at the row's edge.

- Chat: the working line ("✻ Shimmying… 12s · ↓ 1.2k tokens") is the last line of the
  conversation, where the next text will appear, with the mark in the accent colour. The strip
  between the conversation and the message box is gone.
- Chat: Stop is the round Send button, as a square, while a turn runs and the box is empty. With
  a draft the button sends (the draft is queued, as before) and Stop is a small square left of it.
  Stop is dimmed while it cannot be used. The box reads "Queue the next message…" then, and no
  longer shows a notice bar to say so.
- Chat: "Run in background" stands at the right of the running command's line instead of in a
  card of its own. The card still shows when there are agents to stop or something to report.

- Chat: one column. Claude's answers start at the column's left edge, without the ✳ mark or an
  indent; your messages are in a neutral grey bubble on the right; the message box and the cards
  are as wide as the column, so the draft, a card's text and the answers share a left edge. The
  reading width setting still sets the column; at Full the box stops at 900 px. The Session view
  beside a terminal drops the mark and the indent too.
- Chat: the message box is a raised, rounded box with a soft shadow, and its border no longer
  turns to the accent colour with the keyboard. The draft is in the interface font at 15 px, not
  the monospace one. Send is a round button with an up arrow: in the accent colour when there is
  something to send, grey when not.
- Chat: "Jump to latest" is a round button with a down arrow over the foot of the conversation,
  shown only after you scroll up, with a dot once newer messages arrived. "Following latest" is
  gone.
- A drag no longer goes on after the window loses focus with the mouse button down (Alt+Tab, a
  dialog of another program). Windows sends no button release then, so the list's or the session
  view's divider, a terminal selection, a scrollbar thumb or the Markdown panel's divider in the
  session view, the palette's field and the colour picker in Settings kept following the pointer
  after coming back, with no button held. Each now ends where it was dragged to.
- Chat: the answer field of a question or permission card ("Type something…", "Tell Claude what
  to do instead…") takes the mouse as the other text boxes do: a click puts the caret where it
  lands (in the box's padding too), a drag, a double or triple click or Shift+click selects, the
  right button opens Cut, Copy, Paste and Select all, and the pointer is an I-beam over it. A
  click only gave it the keyboard before, with the caret left where it was.

## 0.1.4 (2026-11-27)

- Chat: in a named session (every session this app names) Claude Code writes the name into the
  rule over its input, and Chat took the row for earlier text: it never saw an empty, idle input.
  Messages stayed queued, Send now said the input was not visibly empty, and Chat could say Claude
  Code might be waiting for an answer. Chat now reads that rule as the input's border.
- Chat: a new session in a folder Claude Code has not seen asks whether you trust it. Chat
  showed that dialog without its choices (they carry no numbers), so Yes needed the terminal;
  its card now offers both.
- Accounts: Claude Code's settings are the same in every account again. They were shared by a
  hard link to the first account's `settings.json`, which Claude Code breaks whenever it saves the
  file (`/model` does), so every further account had drifted to its own copy (one had lost the
  handover plugin). Now they are copied: before every launch and when the app starts, a change
  made in one account goes to the others; when several changed, the master account's wins.
  Accounts shows the master and lets an account keep its own settings. A few preferences of
  `/config` kept in `.claude.json` (such as Chrome) are shared the same way. Replaced files are
  backed up in `%APPDATA%\claude-switch\settings-backups`.
- Settings › Claude Code: the model, effort, permission mode and theme, and Chrome by default,
  auto-compact and verbose output, saved in the master account and shared with the others.
- Sessions and tabs: "Open working folder" in their menus.
- Sessions: "Continue in another folder…" resumes a session in a folder you pick. Claude Code
  writes on into the same transcript; the app remembers the folder, so the list, its group and
  the next Open follow it.
- New session: a folder that does not exist is offered to be created (Start again creates it).
- Chat: after `/model` (or another command that only prints, such as `/effort`), the session no
  longer reads as a running turn. Chat refused the next command, so the effort could not be changed
  after the model, and said Claude Code might be waiting for an answer.
- Chat: Send now while Claude Code's input does not read empty is kept instead of refused: the
  message goes by itself as soon as the input reads empty, still during the turn. A message sent
  while the input holds text is held the same way instead of being refused, and Chat never clears
  that text. Typing in the terminal still cancels a held message (the draft is kept).
- Chat: when it cannot send because of what it read on the screen, or says Claude Code may be
  waiting for an answer, it keeps the screen and a note of why in
  `%APPDATA%\claude-switch\screen-reports` (on this computer only; the newest 20, at most one a
  minute per tab), so a screen it misreads can become a test.

## 0.1.3 (2026-11-27)

- Development: a check against new Claude Code versions (`tools/screen-recorder`, `tools/cli-compat.ps1`,
  `.github/workflows/cli-compat.yml`) records what the newest Claude Code draws and runs Chat's screen
  readers over it, so a version that breaks Chat is caught before it is met in use. On GitHub it runs
  once per new version and waits for an `ANTHROPIC_API_KEY` secret; on this PC it runs by hand.
- Chat no longer refuses nearly every message in the installed app. Started from the Start menu,
  Claude Code got no `TERM` and drew its input mark as `>`, which Chat did not read as the prompt:
  sends, pictures ("No empty CLI input line for the picture"), slash commands and the Mode chip all
  pointed at the terminal. Claude tabs now start with `TERM=xterm-256color`, and Chat reads both
  drawings.
- Chat takes "ready" from the screen: a quiet, empty input with no working line. A resumed session,
  a turn stopped with Esc, a slash command or a key in the terminal no longer leave "Open the
  terminal to check" or a turn that seems to run forever. An answer that mentions "esc to
  interrupt" is no longer taken for a running turn, and a bell no longer blocks an idle prompt.
- A message sent while Claude Code is busy or still drawing its prompt is held and goes out by
  itself; **Send now** and **Cancel** stay. A slash command waits up to three seconds for the
  prompt.
- A question Claude asks now shows in Chat while it waits (Claude Code writes it to the transcript
  only after the answer): its text, choices and their descriptions, a form's pages and its review,
  with "Waiting for your answer" instead of "Working…". When the terminal is silent for seconds
  with nothing Chat can read, the terminal drawer opens by itself.
- Your own answer to a question: the question card has a field for it, also in forms with
  several questions. Chat types it on the CLI's "Type something" row and confirms only once the
  screen shows exactly that text.
- A permission prompt from a subagent, or one of several tool calls made at once, no longer sends
  you to the terminal. Chat shows the prompt as Claude Code draws it: the tool, whose call it is
  ("from the general-purpose agent"), the command or file, the question and its choices. A long
  one scrolls, and its choices can be clicked once you have seen all of it. Nothing is approved
  that the card did not show: the keys go only while the terminal still shows that same prompt.
  To decline with a comment, use Open terminal.
- Denied permissions are said out loud. A tool call that auto mode blocked, a rule denied or you
  declined now reads "blocked by auto mode", "denied by a rule" or "you said no" in the
  conversation instead of "failed", and a card under the conversation counts the current turn's
  denials and lists what was denied and why. **Review blocked calls…** opens Claude Code's own
  list of calls auto mode blocked (`/permissions`), which Chat shows as a card: choose a call, see
  its command, **Approve** or **Retry now**, then apply. **Ask Claude to retry** puts a sentence
  in the message box and sends nothing.
- Stop before Claude answers: Claude Code puts the message back on its own input, which blocked
  the next send. Chat now clears it there and puts the text back in the message box. When the
  box holds a draft (a second message held behind the first, or one you were typing), Chat leaves
  the message on Claude Code's input and says so, instead of clearing it with nowhere to go.
- More time for a pasted picture to show (20 s) and for a pasted message to appear (5 s).
- Chat: the working line ("✶ Sprouting… (40s · ↓ 3.2k tokens)"), "Waiting for your answer/approval",
  the terminal-answer hint, a read error and Load earlier line up with the conversation's reading
  column instead of the window's left edge.
- Chat: Cut in the message box (right-click › Cut and Ctrl+X) removes the selected text after copying
  it; before, it only copied.
- Chat: undo and redo in the message box: Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z, and Undo and Redo in its
  right-click menu. Typing undoes a word at a time; a paste, a cut, a run of deletions, a completion,
  a recalled prompt or a filled chip is one step each. Sending a message clears the history.
- Chat and the handover editor: Ctrl+Left and Ctrl+Right move by word, and Ctrl+Shift+Left/Right
  select by word, as in Windows text boxes. Before, they moved one character. Ctrl+Backspace and
  Ctrl+Delete remove a word, one undo step each in the message box.
- Settings: **Peek** at the top right of every page. Hold it with the mouse, or hold Space when
  nothing focused uses Space, and the dim and the dialog fade away (instantly with Reduce motion)
  to show the window as it is with the changes already applied, Mica or Acrylic included; a pill at
  the top says how to come back. Let go and Settings returns on the same page, scroll and focus.
  Clicks and keys do nothing while peeking, and switching away from the window ends it.
- Settings › Appearance: the dark and light palettes (and the Terminal page's colour presets) are a
  grid of equal cards, five across, each a small window in that palette: title bar, side pane, text,
  accent button and a terminal with its colours. Names sit whole inside the card; a long custom name
  is shortened, with the full name on hover. The chosen card has an accent border and a check, the
  hovered one a lighter fill, and the keyboard's ring sits outside the card. Dark and light share
  one column grid, custom themes wrap to a further line, and nothing runs into the next setting.
- Handover: **Compact and open…** writes the handover in the background. The dialog closes when you
  press Make handover, and the Review handover window opens by itself when it is ready (after any
  dialog or menu you have open, once you have stopped typing for a moment, and ignoring keys
  already on their way; click in its text or press Tab to edit). The Sessions column shows
  handovers being written (with Cancel), failed ones (with the reason and Retry) and reviews closed
  without acting on them (Review). Closing the window asks first while one is being written or
  waiting to be opened.

- Handover: the review's text wraps at word boundaries instead of in the middle of words.
- Handover: the Review handover dialog's buttons always fit; Copy and Save as… sit on the left, or
  under **More ▾** when the dialog is narrow.
- New session: **Recent folders** is now a scrolling list of up to 200 folders instead of four, newest
  activity first, with the last-active time. It leaves out archived and hidden sessions, sessions
  started by tools while the list hides them, folders that no longer exist, temporary folders and
  Git worktrees (you can still type or browse to those), and counts different spellings of a folder
  once. Type in the folder field to filter it; the arrows, Page Up/Down, Home, End and Enter work in
  it.
- Terminal: a blinking cursor (Settings › Terminal › Blink) keeps an even rhythm in Claude tabs and
  the Chat drawer. Output now restarts the blink only when it moves or changes the cursor, so
  Claude Code's once-a-second counter elsewhere on the screen no longer cuts the off phase short.

## 0.1.2 (2026-11-27)

- Sessions: **Delete session…** in a session's menu, after Archive session…, moves its transcript and
  its own folder (subagents, tool results) to the Recycle Bin and removes its Claude Switch marks and
  summary. It is unavailable, with the reason, while the session runs, is open in a tab or is pinned,
  and checks again when you press Delete. The desktop app's own record is left alone. **Open a copy,
  then delete the original…** deletes the original once the copy is written, and the handover dialog
  has **Delete the original session afterwards** (off by default). The Delete key still hides.
- `/switch-compact` runs the handover in the background and returns at once; Switch shows the new
  tab or continuation, or a notice (a message box when no window is open) when it fails. Leftover
  background job files older than a day are removed at start.
- Chat: questions with several choices (checkboxes) and forms of several questions are answered from
  the chat, one question at a time with Back, Next and Submit; every key is checked against the
  screen first. The `/usage` panel shows as a card with real usage bars.
- Chat: tool calls are quiet one-line rows in the muted colour, so Claude's text stands out; failed
  calls still stand out. Command results and `!` shell output show as foldable cards.
- Chat: **Rewind to here…** on a prompt you typed (right-click), driving Claude Code's rewind list
  with a screen check before every key; you pick what to restore. **Stop agent** for a running
  background agent, and **Run in background** only under the running command's own hint.
- Settings › Chat: the order of the chips under the message box, up to three of your own commands
  as chips, and **Answer menus from the chat**.
- Search by meaning (off by default, Settings › Sessions): a model you pick summarizes sessions from
  the excerpts Suggest names already sends, after a confirmation; search then finds sessions by what
  they were about, **Ask about past sessions…** answers questions, and Topics can group by subject.
- OpenCode: **New OpenCode tab…** runs your normal OpenCode in a folder, and **In OpenCode** in the
  handover preview continues a session there with the handover as the first prompt.
- Themes: your own themes, imported and exported as files, and one consistent control per setting in
  Appearance. Text on a transparent terminal is cleaner, and popups no longer turn transparency off.
- Terminal: Windows Terminal mouse behaviour (arrow pointer, drag to select, right-click copies or
  pastes; Shift when a program uses the mouse). Shift+Enter starts a new line in Claude tabs.
- Chat: a reading width, scrollbars that fade, and a grouped toolbar with an effort meter.
- Side panel: code files get syntax colours, line numbers and indented wrapping.
- Handover: continues in place by default. When a Claude Switch tab runs the session (dialog,
  automatic handover, `compact --open` and `/switch-compact`), Switch sends `/clear` there, follows
  the tab to the new session and sends the handover as its first message, through the Chat view's
  checks; the dialog's button reads **Continue here**. The old session is marked handed over in
  its tab and in Sessions. A step that does not happen in time stops it with the reason and the
  saved file's path. Otherwise, or with a new tab chosen, it opens a new tab as before. Only that
  tab switches to Chat (the default for new tabs is kept), and Claude Code's own name follows with
  `/rename` once the first message has gone.
- Handover: when you give no focus, one is picked locally from the session (coordination, non-code
  work, or the default); the dialog says which and lets you edit it, and Settings › Handovers can
  edit and reset each of the three texts. The summary gains an **In flight and promised** section
  (jobs, workers, reviews and what was promised when they report); "instructions" holds only rules
  still in force; long fields are cut at a line with a visible `[cut]`; Files leaves out temporary
  paths and keeps the 30 most recent; the task list is marked possibly stale.
- Handover in place: never clears the session when you sent a message after the handover was
  made (it stops and says to make it again), and never clears under a draft in the message box.
- Handover: when saving the new session's links fails after continuing in place, they are kept
  and saved again instead of being dropped; a new handover tab that fails to start no longer
  removes an earlier handover's mark from the old session.
- Marks: a session forgotten in one window while the other saw it no longer turns into an empty
  entry that refused pins and names for it; such entries in existing files are repaired on load.
- Saved terminal tabs: a second window no longer replaces the first window's saved tabs with its
  own when it closes while the first still runs. A second window that closes last, after the
  first has gone, saves its own tabs (when it has any) so they are the ones restored next time.
- Handover channel: an elevated window refuses requests from lower-integrity processes; the
  window claims the channel before restoring tabs, so two windows starting together never both
  restore them; a client that connects and never writes no longer blocks later requests; the
  client checks the channel's owner, and a window that cannot create it says so.
- Handover tabs now get the classic renderer too (they name Claude Code by its full path), so
  Chat can send in them; continuing in place in a tab that shows Claude Code's full-screen view
  stops at once and says how to fix it, instead of waiting for the deadline.
- Handover: a tab started with Claude Code's compaction off stays watched after **Hand over
  automatically** is set to Off (it then asks first), and a failed automatic handover asks with
  the dialog next time instead of leaving the session without compaction or handover.
- Two Claude Switch windows no longer stop each other from saving: session marks (names, pins,
  hiding, handover links) and settings apply only each window's own changes onto the file as it is
  now. Only the same field changed differently in both is refused, with a notice naming it, and
  nothing asks for a restart.
- Settings › Handovers: **Where it continues** (This tab, A new tab), **Summary written by**,
  the focus texts (used when you give no focus; editable, with Reset), **New chat starts as** (new
  tabs only), **Hand over automatically** and **When the context reaches**, in that order.
- Chat: new Claude tabs use Claude Code's classic renderer (Settings › Sessions › Classic terminal
  view for Claude tabs, on by default), so Chat no longer refuses every send in fresh chats; the
  refusal now says how to switch the renderer.
- Chat: the first message of a new chat can be sent from Chat, and a tab follows its process to a
  new session after `/clear`, compaction or `/resume` instead of asking to reopen it. A new session
  is shown in Threads as the continuation of the old one.
- Chat: Claude's questions (AskUserQuestion) appear as a card you can answer from the chat; the
  working line says "Waiting for your answer".
- Text boxes (search, name and folder dialogs, Settings) select with the mouse: drag, Shift+click,
  double-click a word, triple-click all, and a right-click menu with Cut, Copy, Paste, Select all.
- The conversation in Chat and Session view can be selected across messages and copied with
  Ctrl+C or the right-click menu (Copy, Select all, Copy message, Copy as Markdown); code blocks
  have a Copy button.
- Chat composer: `@` completes paths in the session folder, Ctrl+R searches earlier prompts, and
  Claude Code's grey next-prompt suggestion appears as a chip that fills the draft.
- The Chat message box is three lines tall and grows with the draft up to about 40% of the view.
- Chat: permission prompts can be answered from a card in the chat, with the tool call and the
  terminal's own choices; the working line says "Waiting for your approval". A card answers ahead
  of a queued draft, which stays queued until the card's keys have gone. A menu that only looks
  like a permission prompt is left to the terminal; words in the conversation above a menu do not
  count for that.
- Chat: a finished plan shows as Markdown in the conversation and is approved from a card with the
  terminal's own choices.
- Chat: the Effort chip shows the level the session started with (environment, `--effort`,
  settings, or the model's default) and follows `/effort` and `/model` typed in the terminal; after a
  compaction Context shows the size the compaction left until the next answer.
- Chat: a Mode chip shows the permission mode and cycles it like Shift+Tab at an idle prompt.
- Chat: messages keep their line breaks; a message of several lines is submitted once Claude Code
  shows it on its input line.
- The two archives have distinct names: the **Archived here** chip is Switch's own archive;
  **Show sessions archived in the desktop app** and the details row **Desktop archive: yes** are
  Claude Desktop's.
- Colour pickers in Settings have Apply and Cancel: Enter or a click outside applies the colour,
  Escape restores the old one. Before, the chosen colour was not applied.
- Unknown command-line options are refused with a short usage text instead of being ignored (an
  ignored typo started the real app); `--help` lists every option, hidden ones marked.
- Appearance: more palettes. Dark: Neutral, Near black, Warm, Blue-grey, High contrast; light:
  Paper, Warm, Cool, High contrast; chosen from swatches in Settings › Appearance, each with
  matching terminal colours, and Claude's accent on every one.
- Markdown viewer: drag the divider to make it wider (remembered), choose a reading width
  (Narrow, Medium, Wide, Full) in its toolbar, and see the file's full path. A bare file name
  such as `CHANGELOG.md` now opens the file of that name Claude wrote elsewhere in the session,
  with the session folder's file offered beside it.
- Settings: switching category pages cross-fades quickly (140 ms); instant with Reduce motion or
  Windows' reduced-motion setting.
- Details panel: background MCP tasks appear in the Shells tab with their status, running time
  and result (the last step is not saved by Claude Code, so it is not shown). Every row's name now
  opens its work: a task its plan update, an agent its transcript, a shell its output.
- Chat: the working line no longer jumps sideways as its spinner animates or its counters tick.
- Chat: pictures, including screenshots and other tool-result pictures, show as captioned thumbnails
  (click to enlarge) instead of a "Picture" bar; a picture that cannot be shown says why. Other
  outputs say what they are with an icon and a kind (PDF, document, link, pull request with its
  repository and number, …), in the conversation and in Details › Outputs.
- Details panel: the Tasks tab follows Claude Code's TaskCreate/TaskUpdate tasks, not only TodoWrite.
- Chat: Claude's readable thinking shows as a collapsed "Thought"; hook errors and hook messages,
  Stop hook feedback, CLAUDE.md files loaded on demand, session recaps and Claude Code's warnings
  show as small rows that expand.
- Chat: slash command output and shell-mode commands (`!`) show in the conversation as rows with
  their output.
- Chat: Claude Code's menus, pickers and dialogs show as cards in the chat and are answered there;
  slash commands no longer open the terminal drawer.
- Chat: Run in background for a running shell command, while Claude Code offers it.
- Chat: an Esc button on cards leaves a menu or declines a question or permission prompt.
- Handover: long sessions no longer fail with "Handover transcript exceeds 64 MiB"; the limit is
  now 2 GiB.
- Handover: `/switch-handover:switch-compact` and `claude-switch compact --open` open the new chat as
  a tab in the running Claude Switch window, beside the source session's tab, instead of a window of
  its own; only when Switch is not running do they start it (with its saved tabs and the new one).
- Settings › Handovers: **New chat starts as** is a list of the agents your accounts really have
  (**None (plain Claude)** first) and **Summary written by** names the OpenCode model. A saved
  agent the target account lacks is shown as missing and skipped with a notice instead of failing
  the launch with `--agent '…' not found`.
- Tabs: renaming a tab that runs a Claude session renames the session (list, search, restored
  tabs) and, at an idle prompt and through the Chat view's usual checks, Claude Code's own name
  with `/rename`, so other sessions can reach it by that name. Plain terminal tabs keep a
  label-only rename.
- Handover: **Hand over automatically** (Off, Ask first, Automatic) in Settings › Handovers replaces
  Claude Code's compaction in Claude Switch's own tabs: at the threshold, after the turn, the new
  chat opens from a handover in the same account, linked to the old one, which stays open marked
  handed over.

## 0.1.1 (2026-11-26)

- Chat: a clearer conversation (your messages in tinted bubbles, Claude's answers without a card,
  tool calls as compact rows grouped under their answer) in the Chat and Session views, the CLI's live
  working line with Stop, and Markdown files that open in a side panel.
- Chat message box: chips for model, effort, context, compact and clear; a "/" list of built-in,
  skill, plugin and own commands with pins; clipboard pictures that really send (the CLI confirms the
  picture before Enter); a queue while a turn runs, with Send now and Cancel; notices that stay until
  their cause changes; word wrap; mouse selection and a context menu; Up and Down through earlier
  prompts, keeping the draft.
- Details panel: clickable Tasks, Agents and Files rows; a Shells tab for background shells with
  their output and Stop through the CLI's own manager; an Outputs tab for artifacts, pull requests,
  links, pictures and files; scrollbars that can be dragged.
- Handover: choose the new chat's agent (dialog, `--agent`, the plugin's `agent:<name>`, a default in
  Settings), and the new chat is named after its source (`--name`). The plugin finds the installed
  app when it is not on PATH, and Setup can add Claude Switch to PATH.
- Accounts: usage is read again after a sign-in; Open Desktop finds the Store-installed app; usage
  rows show figures or say why not; Refresh is no longer cut off.
- Settings in category pages; menus no longer highlight the row underneath; the pointer no longer
  stays a text caret; "Archive session…" says why it is unavailable.
- Not yet tried against a live Claude Code session or the real desktop app; see docs/TODO.md.

## 0.1.0 (2026-11-26)

- First release: a session list, terminal tabs and a Chat layout for Claude Code on Windows, with several accounts, usage at a glance and handovers through OpenCode.
- Known: a translucent terminal background (off by default) has rendering defects with colour emoji and page transitions; fixes are pending in the shared toolkit.
- Prefer scoped subscription limits and show the weekly model breakdown when available.
- Block Chat sends during recognized CLI interactions, require a terminal preview for clipboard
  pictures, and make persisted usage opt-out and restore snapshots safe across cooperating windows.
- Keep project discovery on local fixed drives and open Projects at the top instead of scrolling
  to the old selection. Require native Claude executables and verify the session before handing it over.
- Harden session launch and Desktop handoff, recover damaged settings without re-enabling usage,
  and protect marks, transcripts, profile files and the usage cache from unsafe updates.
- Add Compact and open: an opt-in OpenCode handover with an editable preview, local history, new-session provenance, CLI, and a Claude Code plugin.
- Add a Windows session list with working folders and launch controls for Claude Code.
- Add embedded CLI terminal tabs and separate account logins with shared settings.
- Refuse duplicate session launches and offer to open a separate copy in the CLI.
- Add Recent and Folders views, last-prompt search, status filters and a fuzzy quick switcher.
- Add local names, pins, reversible hiding, and opt-in Claude name suggestions with review.
- Show subscription usage and reset times in the account selector and Accounts page, with a local figures-only cache and a **Show usage** opt-out.
- Use Claude clay as the default accent and show the Claude Switch icon beside the window title.
- Add cancellable conversation search with highlighted excerpts and a selected-session size summary with reported or estimated token counts.
- Restore the normal window rectangle and maximized state; center on the primary work area if no monitor shows at least 100 × 100 px of it.
- Offer to reopen Claude terminal tabs in order, with Ask/Always/Never and the normal resume safeguards.
- Add drag-to-reorder and terminal-tab context menus for account forks, handovers, rename and close; Ctrl+1–9 selects a tab from Sessions.
- Remember the last successful account and app per folder, with editable defaults for Open and New session.
- Add reversible single-session, folder and age-based archiving, an Archived filter, and local Markdown summaries with prompt excerpts and statistics.
- Mark background tabs that need attention and optionally notify through the Windows tray.
- Warn at 80% and 95% usage and offer handover to another account with recent headroom.
- Add an optional tray menu with per-account usage and close-to-tray behavior.
- Share the OpenCode CLI client as the MIT-licensed `opencode-cli` crate; show OpenCode health, running sessions, a guarded restart, and the optional Config Studio shortcut in Settings → OpenCode.
- Open oversized handovers by absolute Markdown path rather than refusing the launch at the Windows command-line safety threshold.
- Add an optional Chat layout over the same embedded Claude Code terminal, with draft recall, tool previews, a details panel and an automatic terminal drawer.
- Group sessions by repository and worktree, proven thread, or topic; add optional Recent sittings and local Related suggestions in details. Keep the original Folder option and add opt-in topics to the existing name review.
- Add live terminal cursor shape and blink preferences, and adjustable background opacity with Mica or Acrylic, including in Chat’s drawer.
- Retry delayed transcript attachment, keep stale tab identities out of routing, and keep Chat drafts blocked until real panes verify their session.
- Keep local name, pin and hide changes out of the UI when saving fails; use the sanitized Explorer path for Session-view Reveal.
- Recognize permission prompts near the input cursor, count picture-only turns for Waiting, and avoid transcript discovery per key and unchanged tray updates per wake.
- Reuse unchanged session and Desktop records on refresh, discard transcript reads that race an append, and reuse one Related index per scan.
- Recheck project metadata on refresh and recognize repository folders such as `comp`.
- Make secondary first sign-in prepare shared projects and MCP settings, claim account folders exclusively,
  and retry worker-account bridge sync from committed settings.
- Keep terminal input active during usage hover; honor cross-window opt-out before displaying figures or
  accepting readings, and retry local usage-lock contention and unsaved warning claims.
- Show unknown session ownership or OpenCode counts when evidence is missing, wait for a committed restart
  on exit, and report window-setting save failures and oversized metadata files.
