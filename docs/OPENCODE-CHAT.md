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
