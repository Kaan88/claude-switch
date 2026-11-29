# Changelog

## Unreleased

- Chat no longer stops with "Claude Code may be waiting for your answer in the terminal" at an
  idle prompt whose last tool call was cut off, as in a tab restored after the app closed while a
  command was running. A command, a message of several lines or one with a picture now goes
  there too, also when the screen is caught half drawn between the paste and Enter. A permission
  prompt, a question, a menu or the "Recently blocked" list still stops Chat, as does any screen
  that does not show Claude Code's input box (a prompt too tall for the terminal among them).
  In the first moment after Chat first sees such a call, a message or command waits instead of
  going at once.
- Sessions search no longer matches letters scattered through a long prompt or title, so a word
  that no session is about finds nothing. Prompts, titles and paths match whole words or word
  starts; names, folders, branches and topics still match loosely, but only by word starts or
  runs of letters. Every word must match, and `"a phrase"` matches as written.
- Search results rank the exact name or title first, then words in the name or title, then the
  folder, then the prompt, newest first among equals. The quick switcher uses the same search.
- Search filters: `title:`, `name:`, `folder:` (or `in:`), `prompt:` and `branch:`, combinable
  with plain words, also with a space after the colon (`title: turkish`). The search box's
  tooltip lists them.
- A search word that starts with punctuation or is an emoji (`.env`, `#42`, `--resume`) matches
  as written, and `~/.claude` or `./src` finds the path; `c++` no longer finds every word
  starting with "c"; "server" finds "HTTPServer", while "fs" does not find "PDFs". Quotes and
  brackets around a word (`'turkish'`, `(draft)`) and a full stop or comma after it are ignored.
- In conversations, `name: code-review` with nothing else typed looks for "code-review", and
  filters alone ask for a word to look for.
- When the search finds nothing, **Search in conversations** (or Enter) looks for the same text
  in prompts and replies.
- While you search, a row of chips (All, Title, Name, Folder, Prompt, Branch) limits the words
  to one field. Typing a prefix such as `title:` lights its chip, and picking a chip rewrites the
  prefixes, mixed ones too, so the picked chip lights. Alt+Left and Alt+Right switch chips from
  the search box.
- **In conversations** (Ctrl+Shift+F) takes `title:`, `name:`, `folder:` (or `in:`) and `branch:`
  to choose which sessions to search: `in:cornell caustica` looks for "caustica" only in sessions
  in a "cornell" folder. Its chips do the same, without Prompt. When you switch from the list,
  a folder filter (the Folder chip, `in:` or `folder:`) carries over; other chips and filters
  turn back into plain words, which are then searched for in the conversations.
- A filter with nothing typed after it yet, such as `in:`, shows the list as an empty search
  does: archived sessions stay hidden and threads and groups stay folded. The quick switcher
  does the same.
- The All chip clears every field prefix, in the list as in conversations, and is not lit while
  a field filter still applies.
- Search finds "İstanbul" when you type "istanbul" or "ISTANBUL", in the list and in
  conversations.
- In-place handovers wait for the first turn to close before typing `/rename`: a completed turn,
  Esc, or an API error such as a usage limit, or else 30 seconds of an idle input. Switch enters a
  late exact echo, or takes back only its own line and retries, even with background agents
  visible. A name too long for one input row is read as Claude Code wraps it, and what is left
  of it after a take-back that clears one row is taken back too. A rename left on the input is
  said in Chat with what to do, until the input no longer shows it, also when a key in the
  terminal ends the take-back. A name that could not be read back (combining marks, emoji
  variants, skin tones or flags; across rows, repeated or unusual spaces or a part without spaces
  wider than a row) is not typed.
- Chat reads **Recently blocked** even with the CLI input box and agent list below it (or a
  notification between), with its top scrolled off or on a narrow terminal; an answer that quotes
  the dialog's footer under an earlier prompt or in Claude's reply no longer blocks Chat. A
  footer-like line Chat cannot place holds sends with a notice of its own. Stop and Chat's Escape
  shortcut cannot apply approval marks, and refuse with a reason while a footer offering to apply
  them is on screen, even wrapped or quoted; use the explicitly labelled button. Question and
  permission cards press no key while such a footer is where the list's would be. On a narrow
  terminal the list is recognised wherever Claude Code wraps its footer, mid-hint included, and
  also while a call cannot be marked there (a footer without "r to retry" and "Enter to
  approve"). The goal proposal's card keeps its choices. The list is also held in the states
  Claude Code draws differently: with the keys on its tab row (after Up from the first call, when
  the footer shows other hints and the selected tab is drawn on a colour), for the moment after
  one Ctrl+C ("Press Ctrl-C again to close"), on another tab of the dialog while marks wait there
  for Esc, with more calls than fit, with a long command, and with a footer in words Chat does not
  know. Stop and Escape also refuse while the line "Esc will approve …" is on screen. Blocked
  calls are never offered as plain choices.
- A goal kept by Switch, as a softer stand-in for Claude Code's `/goal`: set one line per session
  from the tab's menu or the message box's right-click menu. After each turn of the main session
  Chat sends a short reminder to continue toward it, and the tab and Chat show “Goal · 2 of 5”.
  The reminder asks Claude to end its reply, when one applies, with a status line on its own as
  the very last line: `GOAL STATUS: MET`, `GOAL STATUS: BLOCKED - <why>` or `GOAL STATUS: WAITING
  - <what for>`. Only that last line is read, so instructions repeated back, recaps, lists and
  negations elsewhere in the reply never count, and MET counts only with nothing after it. The
  goal also stops after five reminders in a row (Settings › Chat) or fifteen in all across
  handovers, and when you send a message or press Stop. WAITING holds reminders until a turn
  starts on its own; it doesn't use the streak limit, but still counts toward the total. MCP
  tasks started since Claude Code attached to the session (including by the turn running when
  the goal was set, or by a turn of your own before Resume) hold reminders until they report;
  older ones, such as a task from before a `/resume` that never reported, do not. A task that
  has held the goal for ten minutes pauses it, each on its own clock, so other tasks starting
  and reporting do not keep a stuck one waiting; Resume from that pause skips the tasks it
  timed out on (a task started while it was paused, or still within its ten minutes, holds it
  again for the rest of its ten minutes), and editing the goal keeps them skipped and the
  others' waits. Resume of a goal read back after a restart waits only for tasks started since
  Claude Code attached to the session. A status line counts only from a turn that a reminder
  Switch entered for the goal's current wording started, or from a handover's own first turn when
  the handover named the goal in that same wording, and only as that turn's final text: never
  from a turn you, a task notification or another session started (nor from the reminder's words
  sent by hand), never from a thought, and not when a tool call or anything else followed it.
  A reminder's status is still read when a task notification or another session's message
  started the next turn before Switch looked, from the reminder's own turn only. A handover's
  first-turn status still counts when Switch's `/rename` or a quick `/model` was recorded after
  it. A reminder Claude Code took as a queued message into another turn is sent once more
  instead of pausing the goal. A status is taken only once the CLI's screen has rested for two
  seconds and nothing of the turn (such as a blocking Stop hook's feedback) followed it, so a
  Stop hook that keeps Claude working can no longer leave a goal marked met; a Stop hook's
  non-blocking error or message does not take the status away. If the screen never settles, the
  goal pauses after a minute and says why. A Stop hook that stopped Claude pauses the goal with
  the hook's reason instead of sending Claude back, and Chat shows that stop as its own line
  rather than as "Stop hook feedback". A `/model` or `/effort` typed right after the reminder's
  turn no longer hides that turn's status. A turn Claude Code starts by itself (a wake-up Claude
  scheduled, its own continuation after a usage limit reset) is never read as the reminder's
  answer: it wakes a waiting goal, and its end lets the next reminder go. A running workflow, and
  a background agent the terminal's list does not show, hold reminders like an MCP task until
  they report or are stopped. A command Claude Code moved to the background by itself (a build
  or test run whose time ran out) and a background PowerShell command now count as background
  shells, in the goal and in the Details panel. When the transcript
  is read again from scratch, the goal starts counting there and sends its reminder again. A still-running subagent also
  pauses the goal after ten minutes. A running background shell holds a reminder for up to ten
  minutes, then the reminder goes when the normal send gate allows it.
  The goal never interrupts a question, permission card, draft or handover, follows the session
  through Switch's handover, and comes back paused after a restart. Claude Code's own `/goal`
  and hooks are not used.
- The handover dialog's delete box works for a pinned session, and the pin moves to the new
  session once the handover has succeeded (the old one is unpinned, deleted or not). A failed or
  stopped handover changes no pin and deletes nothing. Into OpenCode a pinned original is still kept.
  A pin set or removed in another window just before counts, a new session you pinned yourself
  keeps its pin, and a new tab that fails to start leaves no trace of the session in `marks.json`.
- Handovers retry unreadable parts and merges once, allow honest `unknown` fields along the way,
  and stop before saving or continuing if the final summary is empty. A summary with only one
  usable field says so.
- Long in-place handovers can give the one-time Yes on Claude Code's two-choice Read prompt for
  the exact saved Windows path, even when Claude Code records `/clear` before the first message.
- Automatic handover waits for background agents, shells and MCP tasks. The tab says why it is
  waiting, and Switch offers a manual handover after two minutes without dropping the automatic
  one when the work eventually finishes. It tracks resumed agents, automatic shell moves and
  confirmed task stops, and checks only new records since the current terminal attachment.
- Retrying an automatic in-place handover because the session changed before `/clear` no longer
  leaves unused saved revisions. Such retries stop after two for a session, then Switch asks; a
  tab whose identity is being rechecked waits instead of retrying.
- An automatic handover that cannot go on keeps its summary as a saved handover (and names it)
  while the session is unchanged, and a refused `/clear` after saving waits for the gate's retry
  instead of failing, but stops if the session changes meanwhile; the gate rechecks that in the
  same tick as typing `/clear` and as its Enter, and never runs it from its own deferred wait. A
  handover's `/clear` still in flight when the handover stops, or when the user has typed or left
  something in the box, is taken back, never entered; one not taken after its Enter stops the
  handover at once, and the handover goes only into the session `/clear` started. A `/clear` the
  user types is never held by it. A handover's `/clear` whose Enter could not be written is
  taken back off the input (or the user is told it is still there, or that it may have run), and
  typing in the terminal while it waits stops the handover with that reason. Bookkeeping Claude
  Code writes while idle no longer counts as a change, but a transcript seen shorter or written
  again at the same size stays a change for as long as its summary is in use, and a summary whose in-place start fails is kept. A tab whose session is being
  rechecked waits before `/clear`, and a summary that finishes then is held for it.
- An in-place handover no longer runs out of time while Switch cannot act. A minimized window
  or an open dialog used to let its deadlines pass, so it stopped on return (an automatic one then
  only asked from there on), and after `/clear` that left the session cleared without the
  handover. Now that time does not count, nor does time the tab spends behind another once
  `/clear` has run; the automatic Yes for the handover's Read waits the same way.
- A notice left in the message box (from an earlier handover, say) no longer holds the next
  handover's `/clear` or its first message until the deadline. A session check that cannot be
  read once is tried again a second later instead of ending the handover 90 seconds on.
- A handover counts as sent only when Switch has entered that very message. Cancelling the queued
  handover and emptying the box no longer marks the old session handed over (or deletes it).
- A handover with Windows line breaks is sent after `/clear` instead of being refused there, and
  stray control characters in quoted prompts or commands no longer fail a finished summary.
- A summary whose fields only say there is nothing ("None", "Nothing yet.", "No open items.",
  "(none)", a dash) counts as empty and is not handed over; a field the model answers as a list
  is kept.
- A handover waiting after `/clear` for its tab to be shown says so (a bar, a mark on the tab, a
  tray notice). Handovers in several tabs go one at a time, so a second one no longer takes the
  front from the first. Closing a tab or the window says what becomes of a handover still
  continuing there.
- Text Switch typed is no longer given up on after five seconds while the window is minimized or
  a dialog is open.
- A transcript record still being written no longer stops a handover or drops its summary; it is
  read again a moment later.
- If the handover's Enter could not be written, Press Enter finishes that handover; it is never
  pasted and sent a second time. A cancelled handover send stops at once and says so.
- The `/rename` after an in-place handover waits for the handover's own first message, not for
  the `/clear` record at the head of the new session, so it is no longer left on the input.
- The automatic Yes also works when the saved file's path is very long, and a transcript record
  caught half written is read again before a summary is dropped for it.
- A handover summary followed by a quoted partial object (such as a config's
  `{"instructions": …}`) keeps the fuller answer.
- Automatic handover also waits for workflows and other asynchronously launched tasks, and for
  work launched before a `/clear` (or `/resume`) in the same tab that still reports into the new
  session, even after several `/clear`s or a deleted earlier transcript; earlier transcripts are
  read once in any handover mode and their files closed. Work from one that cannot be read keeps
  later sessions of that process unverified; one that ends in a record still being written is
  read again until it has made no progress for 20 seconds, rather than counted as unreadable. A report naming no call
  no longer closes a revived agent, and an agent launch without structured data is tracked only
  by Claude Code's exact launch text.
- Switch keeps the saved terminal tabs and the window's place and size up to date while it runs,
  not only when it closes. After a frozen PC or a crash it reopens the tabs you had open, not
  those of the run before. A save happens shortly after something changes (a tab opened, closed,
  moved or split, a new session after `/clear`, a handover or a fork, Chat turned on or off, the
  window moved) and writes only when something did change. The writing happens beside the
  window, so a slow disk does not make it stutter. A second window still never replaces the
  first window's tabs and does not write `window.ini` while it runs. Tabs offered for reopening,
  or still being reopened, stay saved beside the tabs you open meanwhile. After `/clear`
  or `/fork` a tab stays saved as its last conversation until the new one exists. A second
  window whose first window crashed takes its place within about 10 seconds and saves from then
  on. When another window replaced the saved tabs, an info bar says this window no longer saves
  its own, with a button to save them anyway. A failed save is tried again less and less often
  and reported again after it once worked.
- More of that crash safety, found in review:
  - When Windows shuts down or restarts, it ends the programs in the tabs before Switch. Tabs
    whose program has just ended now stay saved while Switch runs (OpenCode tabs and tabs just
    after `/clear` used to drop out in those moments).
  - A second window's tabs are no longer lost when the PC freezes or Switch crashes: each such
    window keeps them in a file of its own, and the next start offers them together with the first
    window's. Closing a second window normally still does not keep its tabs.
  - An offer to reopen tabs that you did not answer is kept when you close Switch with other tabs
    open, and so are the tabs of a first window that crashed while a second one took its place.
    They stay until you reopen or dismiss them.
  - A new conversation whose first message you were still writing is saved for that draft and
    comes back as a new session in the same folder with the draft in the box. Nothing is sent.
  - If the saved tabs cannot be read at the start (another program holds the file), Switch tries
    again by itself, never writes over them, and shows a lasting bar with **Try again** until it
    can. A close that failed to save no longer stops the saving for the rest of the run.
  - A handover that continues in the same tab stays marked as not opened until its first message
    is taken, so a crash in between offers it again at the next start.
  - The window's size is saved after a resize alone, and a save of the tabs is flushed to disk so
    that a power cut right after it does not bring the older file back.
  - The offer to reopen tabs no longer grows when you keep ignoring it. A tab is offered once
    however often it was saved, a session that no longer exists leaves the offer, and a tab you
    were offered in three runs and each time passed over for other tabs is not offered again. The
    tabs that were open when Switch last ended are always all offered.
  - A second window closed within seconds of the first window's crash keeps that window's tabs
    beside its own instead of replacing them.
  - A handover that another Switch window still has, waiting or being delivered, is not offered a
    second time by a window started meanwhile.
- A written handover is saved as soon as it arrives, not only when you open it, and shows under
  the session's **Handovers…** at once. Dismissing it (✕) deletes that copy. If Switch crashes or
  closes before you open it, it waits in the Sessions column at the next start with **Review**
  and ✕; nothing is opened or sent by itself.
- Chat's message box keeps what you typed, and the files attached to it, with the saved tabs.
  A reopened tab gets its draft back in the box; it is never sent by itself, and a message that
  was waiting to be sent comes back as a draft. Attached files that are gone are left out. A very
  long draft is shortened, or left out, so it can never cost the saved tabs.
- A handover that continues in the same tab links the new session to the old one, and queues its
  `/rename`, as soon as the tab follows Claude Code to the new session, so a crash before the
  first message is confirmed keeps the chain. A pending `/rename` is saved with the tab and sent
  again after reopening. A handover that stops leaves the links as they were.
- Folded folders in the Sessions list and the Chat drawer's height are remembered between runs.
- Temporary files left by a crash during a save are removed at the next start (only Switch's own,
  in its own folder, and only those older than ten minutes). A branch made on a drive without hard
  links can no longer leave a half-written transcript behind.
- Further accounts no longer ask before every memory write. Claude Code asked because their
  `projects` folder is a link to the first account's. Switch now tells Claude Code, when it starts
  a session for such an account, that the memory is in the first account's folder, so Claude Code
  sees its own memory folder and writes without asking. Sessions already open ask until they are
  started again.
  - This uses a Claude Code variable that is not documented (`CLAUDE_CODE_REMOTE_MEMORY_DIR`). The
    CLI compatibility run now checks that a memory write still goes through without a prompt.
  - With it, subagents that keep memory for the user share the first account's `agent-memory`
    folder too, instead of one per account.
  - An account with a `projects` folder of its own, and the first account, are started as before.
  - Switch does not add anything to `permissions.additionalDirectories`. If you added the
    `projects` folder there by hand, it is no longer needed; Switch leaves it where it is.
- Settings shared between accounts are safer:
  - A missing or empty `settings.json` in a sharing account, the master's included, is filled with
    the shared settings. It can no longer replace every account's settings with almost nothing.
  - A settings file from an account that had none at the last sync, such as one Claude Code just
    made, no longer replaces the shared settings.
  - Saving on the Claude Code page, and on its Advanced page, first brings in another account's
    unsynced change instead of overwriting it, and says so. It waits while another account's
    settings cannot be read. A read-only file in some other account no longer stops the save: the
    accounts it did not reach are named.
  - A `settings.json` that starts with a byte-order mark is shared, and keeps its mark.
  - An account whose settings could not be written, such as a read-only file, gets them at the
    next sync. Before, its old settings came back to every account at the next sync and undid the
    change. If you change a setting in that account meanwhile, both changes are kept; where both
    changed the same setting, that account's newer value stays.
  - A `.claude.json` that starts with a byte-order mark is shared too, and keeps its mark.
- Chat shows a permission request taller than the terminal, such as creating a memory file, as a
  card. Before, it said "Answer the permission question in the terminal." While the terminal is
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
