# Native chat for OpenCode tabs

Status: **started 2026-12-16** on `feature/opencode-native-chat`. Off by default, behind a setting.
The full plan this was cut from is [OPENCODE-CHAT-PLAN.md](OPENCODE-CHAT-PLAN.md); where the two differ,
this file wins.

## What it is (owner, 2026-12-16)

A plain chat view over OpenCode's own server API, in our GUI: new chats and the tab's own session
again after a restart, live answers and reasoning, tool cards, message box and Stop, permissions,
questions, model and agent choice, and the same session in OpenCode's terminal as the fallback.
Not included: goals, handovers, side panels, undo, usage, accounts, a session browser. No web view,
and no OpenCode crates as dependencies (small MIT pieces may be copied with credit).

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

## Stages

0. Record a throwaway session on a private server (`docs/OPENCODE-CHAT-CONTRACT.md`, fixtures), and the display trial. **Report to the owner before going on.**
1. Connection, events, session state. 2. Sending and Stop. 3. Pane, tabs, restore. 4. Permissions, questions, pickers. 5. Checks against a real server, release gate.
