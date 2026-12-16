# Native chat for OpenCode tabs

Status: **started 2026-12-16** on `feature/opencode-native-chat`. Off by default, behind a setting.
The full plan this was cut from is [OPENCODE-CHAT-PLAN.md](OPENCODE-CHAT-PLAN.md); where the two differ,
this file wins.

## What it is (owner, 2026-12-16)

A plain chat view over OpenCode's own server API, in our GUI: new chats and the tab's own session
again after a restart, live answers and reasoning, tool cards, message box and Stop, permissions,
questions, model and agent choice, project session search, and the same session in OpenCode's terminal
as the fallback. There is no web view or OpenCode crate dependency.

## Opening a session

- Choose **New OpenCode tab…** in the top bar’s **⋯** menu or the command palette (Ctrl+K).
  Pick a folder. **Settings → OpenCode → Use Switch's own chat for new OpenCode tabs** selects
  native chat when on and a terminal when off. Handovers still start a terminal with the first prompt.
- In a native chat, type **/sessions** and press Enter, or use the **/ …** button. Search by title
  and use the arrow keys and Enter, or click a row. The picker shows root sessions in this folder
  by most recent update, with times in local time. The check mark identifies the current session.
  **New session** opens another blank chat. Choosing a conversation opens its own tab or focuses
  its existing tab, even when the picker was opened in a blank chat. If a session moved,
  choosing it in the new project reconnects its existing tab there, keeping the draft and
  reconciling unsent messages without sending them. Unfinished answers and rejection reasons
  follow the tab in memory and reappear when matching requests load. This also works if the first create reply
  was lost and the server verifies the planned session ID. If a send or Take Back is still
  being saved, wait for the save to finish and select the session again.
- The terminal tab menu and palette offer **Open in Switch's chat** or **Browse sessions in
  Switch's chat…**. Both open a blank chat with the project picker. OpenCode can change sessions
  inside the terminal, and `/api/session/active` only reports work in progress. When the launch
  session is still listed, **Started with** marks the suggested row. Confirm it or pick another.
  A selection made while loading takes priority over the suggestion. Reopening saved terminals
  as chats gives each tab its own picker. Until a choice is confirmed, a blank picker tab saves
  as its original terminal row, including its launch hint and split layout.
- Switch checks the selected session's directory and project again before opening it and on
  attachment. If verification fails, the picker refreshes. Switching tabs cancels any pending
  choice. Terminal pickers keep their search and selection when you return. Other pickers
  close when you switch tabs. Repeated Enter presses cannot activate rows. A toolbar
  command preserves drafts, including leading spaces and unrelated slash tokens.
- The manual reopen banner offers both modes, with the configured mode highlighted. The choice
  applies to the eligible OpenCode tabs in that batch. A saved draft, unconfirmed session or
  unsent message always returns to native chat. Automatic restore keeps the saved mode and defers
  saved terminal IDs for a click. For a terminal without an ID, Switch looks up the newest
  root session in the folder. If automatic restore finds one, press Enter or choose
  **Reopen session in OpenCode** from the tab menu to confirm the launch. Switch rechecks the
  session ID, directory and known project after confirmation. After five seconds it repeats
  verification, including the folder search if the previous list was empty. **Started with**
  appears only after a terminal launches with a session ID. Switch skips duplicates with a
  notice and starts fresh only for an empty list. The terminal tab opens
  immediately in its saved position and shows **Finding the session…**. Claude tabs and keyboard
  shortcuts work while the lookup runs. Switch saves the original row in place until the terminal
  starts. If verification fails, press Enter in the tab or choose **Retry session lookup** in
  its tab menu. Under **Never**, an update recovery offer survives until the terminal starts,
  the chat picker is confirmed or the tab is closed.
  Each lookup has five seconds across all pages and checks. Duplicate detection uses native
  chat IDs and terminals launched in that batch. Earlier terminal launch hints cannot block a
  chat from reopening. Saved split shells reopen in their own tabs
  when the main pane becomes a chat or reuses another tab.

## Sessions and the command palette

**Show OpenCode sessions** is on by default. Use the switch beside Archive in Sessions
or the same switch in **Settings → OpenCode**, just below the chat preference. It controls
both Sessions and Ctrl+K. Turning it off removes the OpenCode rows and leaves Claude’s
selection, transcript index and scan alone. The chat’s folder-specific `/sessions` picker
works either way.

With **All** selected, look for the **OpenCode** badge beside the folder. Search by title
or folder, including `title:` and `in:`. The palette searches titles and shows OpenCode
and the folder in the hint. The rows use the server’s last update time. Claude’s pins,
threads and group order stay in place. Claude-only filters and conversation search,
handover, usage and account history use only Claude sessions.

The list refreshes in the background on enable and alongside a normal refresh. It reads
the chat server registration, checks compatibility and walks `GET /api/session` without a
directory filter. All pages share a five-second deadline. Only unarchived root sessions
are shown. A missing server, timeout or error leaves the list with a quiet **Unavailable**
beside the switch. Listing never starts a server, invokes the CLI or writes OpenCode data.

Switch automatically selects only Claude rows. To open an OpenCode session, select it
with the arrow keys and press Enter, double-click it or choose it in Ctrl+K. If new rows
would change a pressed row or displace the selection from the palette results, reopen
Ctrl+K to see them. Both clicks in Sessions must hit the same target. A selected row
follows its session ID across refreshes. Enter verifies the folder and project displayed
when you press it. Switch reuses an open tab when possible. A terminal’s launch ID and
folder are the only available hint if someone changed sessions inside the terminal.
For a new tab, **Use Switch's own chat for new
OpenCode tabs** chooses native chat or `opencode --session`. The first terminal launch
asks for confirmation. Switch verifies the ID, directory, project and root status before
opening or reusing a tab, after any confirmation. During that check Switch ignores input
so it cannot reach the previous session. Escape cancels. The check ends within five seconds.
Switch ignores repeats of the opening key and any keys pressed during verification
until you release each one, even after cancellation or failure.
Reusing a split terminal focuses its OpenCode pane. A remaining shell alone
does not count as a running OpenCode session.

The private live harness’s `live_18` scenario creates sessions in two folders, lists both
and verifies each target. Run it through `tools/opencode-record/live.py` only.

## Decisions

1. Claude's tabs must not change in behaviour.
2. Attach to the owner's running OpenCode server. Start one only on an explicit click: a start, and
   `opencode --session`, can replace a server of another version that another app is using.
3. Closing a tab leaves the session running in OpenCode. The terminal opens in a tab beside the chat.
4. **Sending while a turn runs is allowed.** The server queues it; the message shows as "Queued" until
   the server says it was delivered. (The full plan forbade it to keep the first version simple.)
5. A message keeps one id for its whole life and is never sent again by itself. When the answer to a
   send is lost, look for the id in the messages and the inbox; if it is in neither, say so and let
   the user send it again. A resend can bring back a cancelled message.

## Cut from the full plan (kept there)

| Cut | Instead |
|---|---|
| The crash journal and the durable event log check | The unsent or uncertain message is saved with the tab's row |
| Every form type | Text, one choice, several choices, yes/no; anything else points to the terminal |
| A conversation display of its own | First a trial: can the transcript rows and painting of `view/ui` draw it without touching Claude's behaviour? |

## What stage 0 settled (2026-12-16)

Recordings: [OPENCODE-CHAT-CONTRACT.md](OPENCODE-CHAT-CONTRACT.md), from 2.5.1 and 0.0.0-dev-1441 on a
private server with a stub model (`tools/opencode-record`).

- **Display: reuse ours.** `Model::in_memory()` feeds `view/ui` from memory and looks like Claude's Chat.
  The pane, connection and sending stay separate.
- **A message sent during a turn** goes in when the current step ends (`steer`, the default); `queue`
  waits for the whole turn. Use `steer`. "Queued" ends on `session.inbox.delivered`.
- **Sending an id again is never a harmless retry:** it brings back a cancelled message, and for a
  delivered one it starts an empty run. Decision 5 stands. The event log holds no history, so the
  full plan's log check would not have worked.
- **A turn ends** with `session.execution.succeeded`, `.failed` or `.interrupted`; no `session.idle`
  event comes. Whether a session runs is asked from `/api/session/active`, never from `time.busy`.
- **After a server crash** nothing goes on by itself: the turn's unfinished text is gone and waiting
  messages stay in the inbox. Chat says so and offers to go on; it never does it unasked.
- **After a cut event stream** text is missing until `session.text.ended` or a snapshot, which does hold
  the partial text. Deltas carry no position: never append them over a gap.
- **`execute` can hide a failure:** it reports success with `metadata.error: true`; look there and at
  `metadata.toolCalls[].status`. The first progress frames have no `toolCalls`.
- **A plain Reject** stops the turn on 2.5.1 with direct tools, but not inside `execute`.
- The model list can be empty for a moment after a server start: ask again.

Not recorded: a graceful server swap, provider retries, `opencode --session`.

## Stages

0. Record a throwaway session on a private server (`docs/OPENCODE-CHAT-CONTRACT.md`, fixtures), and the display trial. **Report to the owner before going on.**
1. Connection, events, session state. 2. Sending and Stop. 3. Pane, tabs, restore. 4. Permissions, questions, pickers. 5. Checks against a real server, release gate.
