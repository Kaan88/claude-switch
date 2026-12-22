# Native chat for OpenCode tabs

Switch opens new OpenCode tabs in native chat by default. An explicit choice in Settings takes precedence.
The full plan this was cut from is [OPENCODE-CHAT-PLAN.md](OPENCODE-CHAT-PLAN.md); where the two differ,
this file wins.

It works with OpenCode 2.5, and with other 2.x versions and numbered development builds when the server's
answers have the expected shape. Any other version is named as unsupported.

## Compact timeline and Agents

Click an activity summary to see the calls behind it. Edits, commands, reads, searches,
thinking and other tools start folded. Code Mode contributes its inner actions. A failed
script keeps a failure badge on the summary. Running calls use the present tense.
Repeated edits to a known path count as one file. Notices fold together, except for
provider errors and interruptions, which stay visible. Assistant commentary and
subagents have their own rows.

The side panel uses the same tabs and count badges as Claude chat. Tasks shows
OpenCode to-dos, Files opens the latest turn's diffs, and Shells lists recent commands
and scripts, including Code Mode's inner shell calls. The panel keeps up to 512 calls
and puts running work first, newest first, each with its time. OpenCode's own shell and
job events say which shells still run after the call that started them (a command left in
the background); a running job with no call in the loaded history gets a row of its own.
A shell's time starts when the shell does, after any permission wait. A shell never outlives
the evidence of its end, even when both of OpenCode's end events are lost. One in its call's
foreground (for a script's shell, while that script or its Code Mode job runs) runs while the
call does and ends with the call's exit code. A shell's own exit never decides how its call
ended: a call whose shell (by its shell ID) exited but whose end event was lost only stops
counting as running at the turn's end, and the history read gives its outcome and output. A
shell's specific exit (such as killed) stays when a generic job completion follows it. In the background, OpenCode's list of running background jobs
(`GET /api/experimental/job`; 2.5.1 leaves foreground shells out) is the authority: Switch
reads it when a session opens or syncs again, when a job goes to the background, when the turn
ends and every two minutes while one runs there. A list read after a job went to the background
that leaves it out ends it; a later one naming it brings it back, as does a call that moves
its shell to the background after a reconnect. A failed read is retried after 5 seconds,
doubling up to two minutes, while a background job remains; a server without the list (404 or
405) shows no background job as running. A script's Code Mode job is tied to its call by the
run ID OpenCode gives, which replaces a call found by the job's start; two scripts that
started within the same moment pair with neither. Command output stays in the transcript. Context and
cost, Magic Context and MCP remain below the selected tab.

Worker jobs the chat started show in the Agents tab after its subagents. OpenCode reaches the
workers bridge through its MCP server: a Code Mode script calls `tools.cliworkers.run`, seen only as
an inner call of the `execute` part (`metadata.toolCalls`, its input without an answer), or the
model calls `cliworkers_run` itself. The job id is in the answer ("started job_… on worker …",
the script's own answer for a run inside it, one line per run; a script that returns something
else gives the ids its own `result` calls waited on, else the bare job ids in its answer, at most
one per run call); each id pairs with the run call of the same worker whose label its id spells
(equal, or cut at the bridge's 32 characters), else either one; a call naming neither pairs only
with an id that spells no label, and a run that failed starts nothing. Once the state file is read,
its label, worker and effort win over the call's. The card shows the bridge's state (Running, Queued, Done, Failed, Cancelled, Timed out,
Owner gone, or Not found while no folder holds its file), the label, the worker and the effort
(`effort_label::worker_job`: the call's own, else the state file's, marked "(default)" when the
bridge says so, else the worker's default) and the job id; a click opens it in the Workers tab. The
state is read from whichever of the bridge's folders holds the job's file (`bridge::Watch`, off the
window's thread; OpenCode's folders first, so an id in two folders is OpenCode's): every second while
a job runs with its owner there, every 15 seconds while the only open ones have no file yet (twelve
times, then no more), and never again once each has ended or lost its owner. Running worker jobs count in the Agents
badge and, as steps of their own ("Worker job Synthetic state fixture roundtrip · 2m 05s"), in the
working line.

While a turn works, the working line names what runs now after its timer: the newest running
command (its first line), script or tool with its own time, "and N more" when several run, or
"Thinking" while only the model works. Inside a script it is each call running in it, and each
shell the script started that its list does not show yet; a shell pairs only with a running
call of its own command. A call still open when its step or
turn ends missed its end event, so Switch reads the history again to show how it ended, once
more if a read was already out; an ended call never reads as running again, and a history read
taken before a call started cannot remove it.

The Agents tab lists up to 64 confirmed descendants, including nested agents. Switch
checks parent links on creation and walks paginated child lists on attach and reconnect.
A completed launch can still mean the child is running. Its execution events, pending
requests and the parent's synthetic background result update its state. After reconnect,
a running child absent from the active list becomes Unknown. A saved busy timestamp
or launch record cannot restart the timer. Switch retries reads rejected by a full queue
and reuses completed lookups for unchanged leaf sessions with no pending requests.
Each agent's card, and its header when it is open, gives its model and effort, as a Claude
agent card does ("gpt-6.3-astra · high"). The effort is the variant on the child session's own
`model`, which OpenCode sets for the run whether or not the `subagent` call asked for one
(`"model": "openai/gpt-6.3-astra#max"`); the call's metadata and the agent definitions name none.
A live child's row starts from `session.created` (whose data carries `model`, recorded with 2.5.1),
and the child's own read that follows (`GET /api/session/<id>`), a child list after a reconnect
and `session.model.selected` for the child replace its model and variant, nothing else. It is shown
in OpenCode's own name, also a variant that is no effort level (`persistent`); `none` (thinking
off) reads "no reasoning". OpenCode 2.6.3 writes `"variant":"default"` (or leaves it out) for the
model's own default, which names no level, so the card says "default" rather than guess one. The
header puts state, model and effort on the right, apart from the task's first line, and the card
shortens a long model id before its effort.

Click an agent in the panel or timeline to read its messages and live updates. Back returns
to the same reading position, expanded calls and focus in the root conversation.
Only the selected child's history is loaded. If a live reply started before the reader
opened, Switch refreshes the partial text until the stream catches up. The root keeps
its draft and queue, and permission and question replies still go to the asking session.
Children stay out of Sessions and Ctrl+K.

## What it is (owner, 2026-12-16)

A plain chat view over OpenCode's own server API, in our GUI: new chats and the tab's own session
again after a restart, live answers and reasoning, tool cards, message box and Stop, permissions,
questions, model and agent choice, project session search, and the same session in OpenCode's terminal
as the fallback. There is no web view or OpenCode crate dependency.

## The message box

- **/** lists commands: `/compact`, `/undo`, `/redo`, `/model`, `/agent`, `/sessions` and `/terminal`, then the
  commands OpenCode itself offers for the folder.
- `/undo` takes back the last message and restores the files through OpenCode, and `/redo` puts it back. The undo is
  only staged until the next message is sent.
- **Attach…** adds pictures, up to 20 MiB each, when the model takes them. A long paste shows as a card, also after a
  reopen.

## Waiting for you

OpenCode follows the same notification setting as Claude. A permission or question from
the chat or a confirmed subagent, the end of a running turn (including failure), or a
deleted session can mark a background tab or a tab in an unfocused window. The notice
uses the tab name and “Waiting for you”. It includes no question, answer or error details.
Looking at the tab clears its mark. Answering or rejecting the last request also clears
it. Starting the next turn clears a completion mark while preserving unseen requests.
On restart, the saved tab remembers outstanding request IDs, their sessions, kinds and whether
they were seen. An unseen request gets its mark back when confirmed, without a second notice.
Terminal mode relies on a bell from OpenCode. The saved terminal tab keeps the chat's request
acknowledgements for when the same session reopens.

## Opening a session

- Choose **New OpenCode tab…** in the top bar’s **⋯** menu or the command palette (Ctrl+K).
  Pick a folder. **Settings → OpenCode → Use Switch's own chat for new OpenCode tabs** selects
  native chat when on and a terminal when off. A missing setting means chat.
- **Switch to terminal** and **Switch to chat** sit at the right end of the tab strip. The same
  actions appear in the tab menu and command palette. Switching keeps the tab in place and leaves
  the default alone. Switch asks once before launching `opencode --session`, which can replace a
  running server of another version. A blank chat starts a fresh terminal. Wait for pending sends
  (including **Send again**) and Take Back requests to be confirmed before switching.
- When you switch back to the same chat, Switch restores the top message and your position
  within it. It can load up to ten earlier pages to find the message. If the message is
  unavailable or you choose another session, the chat follows the latest message.
- The terminal keeps the draft, including text returned by Take Back, and unsent messages with
  their original IDs. Choose the same conversation in the project picker to recover them without
  sending. If you have unfinished work, choosing another conversation or typing a new message
  in the empty picker opens a separate chat. Your earlier work stays in the original tab, even
  when the folder is unavailable. **Started with** is a hint because the terminal can change
  sessions. The terminal stays alive until chat attaches.
  Its split shells move to separate tabs. Unfinished answers and rejection reasons stay in memory
  through a switch. **Review unfinished work…** shows them while requests load.
  While a reply is in flight, the card stays locked. After eight seconds it says
  **Still sending…**. A failed or timed-out submission leaves the text available to edit.
  Switch clears an answer or rejection reason only when its own HTTP submission succeeds
  and the text and choices still match. Events and lists can close a request, but cannot
  confirm which answer reached OpenCode. If a reply is lost or times out, the text stays
  available for review even if another client answers. Rejecting without a reason keeps
  any earlier reason. The card reports how the request ended.
  While a later request is open, its error and the reminder about earlier edits appear
  on separate lines below the message box. A request closed elsewhere also
  leaves any local-only answer available for review. A parent session’s list cannot clear
  subagent drafts. Failed or unreadable lists leave the corresponding work intact.
  Choose **Review unfinished work…** in the tab menu to **Copy** the text or choose
  **Discard answers…** and confirm.
  This clears only the answers and rejection reasons shown. It leaves the message draft and
  unsent messages alone. Switch warns before discarding work on **Close**, **Close others**,
  closing the main pane of a split tab, or quitting. **Restart to update** waits until you
  resolve the unfinished OpenCode work.
- If the session was deleted or moved, or its folder is missing, open **Review unfinished work…**
  from the original tab's menu. The scrollable view works offline. **Copy** copies its text.
  **Copy to new chat** puts a copy in a new draft in the original folder when it is available.
  Neither action sends anything or changes the original. When no answers are pending,
  **Close tab…** asks before discarding the original work. When a missing folder returns,
  press Enter to retry opening chat.
- Choosing a session already in another chat focuses that tab, including while OpenCode is
  acknowledging its first message. The original picker keeps its own work. If the original
  session creation was never acknowledged, **New session** keeps the parked draft and starts
  with a fresh ID. It never reconnects to the earlier ID.
- A parked draft or unsent message stays recoverable while a terminal is reopening, even if
  another terminal has the same folder or launch ID. Closing a second window saves this work
  in its private recovery file. Ignoring the reopen offer leaves the work available for manual
  retry. If a session is already open, Switch keeps different saved drafts separate. A duplicate
  terminal with work stays in its tab for retry. A duplicate chat with work stays in the reopen
  list. Close the other session tab before retrying. A late lookup leaves the selected tab and
  its message box untouched.
- **In OpenCode** sends the handover text as the first message in a new chat in the original
  folder. It uses the message box's save-before-send path. If the connection or hand-off fails,
  review the message in the box. A refusal to create the session or accept the prompt also
  returns the text to the box. If a reply goes missing, Switch checks the original message ID
  before offering a retry. Restarting never submits it. With chat off, the existing terminal
  prompt and long-prompt file handling apply.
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
  applies to the eligible OpenCode tabs in that batch. A native chat with a draft, unconfirmed session or
  unsent message stays in chat. Work saved inside a switched terminal stays with that terminal. Automatic restore keeps the saved mode and defers
  saved terminal IDs for a click. For a terminal without an ID, Switch looks up the newest
  root session in the folder. When prompted, press Enter or choose **Reopen session in OpenCode**
  from the tab menu. Before the first launch, Switch activates that tab and displays the server
  replacement warning. Only **Open** accepts it. **Cancel** leaves the warning in place for
  the next attempt. Switch rechecks the
  session ID, directory and known project after confirmation. After five seconds it repeats
  verification, including the folder search if the previous list was empty. **Started with**
  appears only after a terminal launches with a session ID. Switch skips a duplicate with a notice
  only if it has no unfinished work. It starts fresh only for an empty list. The terminal tab opens
  immediately in its saved position and shows **Finding the session…**. Claude tabs and keyboard
  shortcuts work while the lookup runs. Switch saves the original row in place until the terminal
  starts. If verification fails, press Enter in the tab or choose **Retry session lookup** in
  its tab menu. **Retry opening chat** returns to chat. Typing in a restored picker with earlier
  work leaves that original tab in chat recovery, including after restart. Under **Never**, an update recovery offer survives until the terminal starts,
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
when you press it. Switch focuses an existing Switch chat for that session, even when
new tabs default to terminals. A terminal can switch sessions after launch. OpenCode’s
`/api/session/active` reports running agents across the server and cannot tell Switch
which session a terminal displays. Switch therefore leaves existing terminals alone.
If no chat has the session, **Use Switch's own chat for new
OpenCode tabs** chooses native chat or `opencode --session`. The first terminal launch
asks for confirmation. Switch verifies the ID, directory, project and root status before
opening or reusing a tab, after any confirmation. During that check Switch ignores input
so it cannot reach the previous session. Escape cancels. The check ends within five seconds.
Switch ignores repeats of the opening key and any keys pressed during verification
until you release each one, even after cancellation or failure.
Reusing a split terminal focuses its OpenCode pane. A remaining shell alone
does not count as a running OpenCode session.

The private live harness checks handover and switching both ways in `live_18`. In `live_19`
it creates sessions in two folders, lists both and verifies each target. Run these scenarios
through `tools/opencode-record/live.py` only.

## Decisions

1. Claude's tabs must not change in behaviour.
2. Attach to the owner's running OpenCode server. Start one only on an explicit click: a start, and
   `opencode --session`, can replace a server of another version that another app is using.
3. Closing a tab leaves the session running in OpenCode. **Open in terminal** still opens a separate tab beside the chat.
4. **Sending while a turn runs is allowed.** The server queues it; the message shows as "Queued" until
   the server says it was delivered. (The full plan forbade it to keep the first version simple.)
5. A message keeps one id for its whole life and is never sent again by itself. When the answer to a
   send is lost, look for the id in the messages and the inbox; if it is in neither, say so and let
   the user send it again. A resend can bring back a cancelled message.
6. **Stop and send now** on a queued message is `interrupt?resume=true`: the step is cut off as Stop cuts
   it off (`resume=false`), and OpenCode then starts the next turn with every message in the inbox. The
   messages stay in OpenCode's inbox until delivered, so Switch holds no text meanwhile and Take back
   still works. The button says it stops: OpenCode has no way to hand a message to a running step, as
   Claude Code's `chat:sendNow` does (owner, 2026-12-17). Offered only while a step runs, and it
   waits while a permission or question is open (stopping would cancel it) or a Take back is
   unsettled (OpenCode resumes its whole inbox). The hub sends a prompt typed after it only once
   the interrupt has been answered, so it never cuts off a turn that prompt starts.
7. **A message waiting when a turn is stopped is held.** OpenCode keeps it in the inbox and does not
   send it by itself (nor after a crash), and Switch does not either: the user pressed Stop. Its row
   says "Not sent" and offers **Send now** (the same call; on an idle session it starts a turn with
   the waiting messages) beside Take back. A new message goes in after the held ones; while it is
   on its way, Send now waits for it. Held is worked out from the waiting messages and whether
   the session stands still, never kept per message. After a step that fails at the provider,
   OpenCode goes on with what waits (checked on 2.5.1), so that is not held.
8. **A server Switch started stops with Switch** (owner, 2026-12-18). Only the one **Start server**
   started in this process: its pid and instance are read from `service.json` right after the start, and
   not noted when the same server was registered before it (the start only found it running). The last
   window's quit stops it with `opencode service stop`, after the window has gone and within five seconds,
   so closing never waits on OpenCode. It is left running, without asking, when `service.json` names
   another server by then (a restart from Settings, or another app's start), when `/api/session/active`
   lists a session that is not idle (a turn, or one waiting to retry), when a listed session has a
   background job, or when either cannot be read. An idle client elsewhere (another app, an OpenCode
   terminal outside Switch) cannot be seen and loses the server; Switch's own OpenCode terminal tabs end
   with the window anyway. Nothing is stopped for an update restart (the new process attaches to it), by
   a second window that could not take the first window's place, while another process's update
   restart is pending, or while another Switch window still runs (its tabs lock is held).

## Cut from the full plan (kept there)

| Cut | Instead |
|---|---|
| The crash journal and the durable event log check | The unsent or uncertain message is saved with the tab's row |
| Every form type | Text, one choice, several choices, yes/no; anything else points to the terminal |
| A conversation display of its own | The transcript rows and painting of `view/ui` draw it (settled in stage 0, below) |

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

## Checking a switch

Run `py tools/opencode-record/live.py --binary "<path to opencode.exe>"` for each build.
The handover scenario (`live_18`) uses the demo terminal. The PTY scenario (`live_21`) runs
the supplied CLI against the private server with `--server`, sends a prompt through Switch's
terminal and checks the original conversation and recovered draft in chat. Add `--shots <folder>`
for its offscreen frames and those of the menu, picker, Sessions and Ctrl+K scenarios.
See the [live runner guide](../tools/opencode-record/README.md) for isolation and options.

For the two offscreen views, set `OC_ACTIONS_SHOTS` to a folder outside the repository and run
`cargo test -p claude-switch opencode_switch_shots -- --ignored`. The test writes
`switch-chat.png` and `switch-terminal.png`.

## Stages (all built)

0. Record a throwaway session on a private server (`docs/OPENCODE-CHAT-CONTRACT.md`, fixtures), and the display trial.
1. Connection, events, session state. 2. Sending and Stop. 3. Pane, tabs, restore. 4. Permissions, questions, pickers. 5. Checks against a real server, release gate.
