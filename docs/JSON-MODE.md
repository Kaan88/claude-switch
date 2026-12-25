# Chat over Claude Code's JSON mode: implementation design

Status: **planned (owner, 2026-12-02; briefly dropped the same day on an overstated Q5).** Owner's
answers so far: Q2 JSON becomes the default only once fully built; Q3 Switch asks about an untrusted
folder itself; Q4 keep the one screen read; Q5 acceptable: Chat loses only its own box for typing
straight into a running subagent (as the desktop app has none), and the user asks the main agent to
message it instead; the agent's own SendMessage is a tool and is unaffected. Stage 0 must also record
whether a stream session receives messages from other sessions. More answers (2026-12-02): Q1 no: a version is taken only
if every check passes, JSON and terminal alike (the start-up version check in TODO, not built yet,
stays the gate); Q7 a setting, off by default; Q8 yes, restored tabs start when shown; Q10 Stop
ends only the turn, as the desktop app does; Q6 build rewind in Chat; Q9 Stop cancels queued
messages and puts their text back in the box; Q11 a plain Deny sends exactly what the terminal's
"No" sends (Stage 0 records it) and stops the turn; a typed reason replaces it. Agent cards and
their live conversations stay (read from the transcripts, as now). Measured the same day: no memory
gain per session (TODO, memory); the gain is update resistance.
Design reviewed once the same day; the review's points are worked in ("Review answers" at the end
lists what was not taken). **Building (branch `json-mode`, 2026-12-02):** Stage 0 recorded (section
"Stage 0: what was recorded": a stream session does receive other sessions' messages; the
terminal's "No" text is recorded and a stream Deny writes the same records); Stage 1 built;
Stage 2 built, behind the setting (off by default): see "Stage 2 as built"; Stage 3 built (moves,
sleep and wake): see "Stage 3 as built"; Stage 4 built and Stage 5 built: see their sections;
rewind in Chat built (Q6): see "Rewind as built"; next-prompt suggestions built as a setting, off
by default (Q7): see "Suggestions as built"; the typing measurement under a stream flood done: see
"Typing under a stream flood (measured)".

How sure each fact is:

- **seen**: in the probe on this PC with Claude Code 2.1.333 (about 15 Haiku runs). The probe ran
  as a child of another Claude Code session and inherited its variables (`CLAUDECODE`,
  `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ID`, the messaging socket, `CLAUDE_EFFORT`,
  the memory folder). Switch removes all of these (`C/launch.rs:33-62`). Stage 0 recorded them
  again through Switch's own launch (section "Stage 0"); every one held.
- **schema**: read in the schema text inside `claude.exe` 2.1.333, or in `sdk.d.ts` of the SDK
  package 0.3.334. Not run.
- **to record**: not known. Stage 0 records it.

Path shorthand: `B/` = `bins/claude-switch/src`, `C/` = `crates/core/src`, `VC/` =
`B/view/chat` (the gate itself is in `B/view/chat.rs`).

Words used here:

- **Stream process**: `claude -p --input-format stream-json --output-format stream-json`, held
  over pipes. One JSON object per line in both directions.
- **Terminal process**: Claude Code as today, in a ConPTY.
- **Engine**: which of the two a tab's session runs in right now.
- **Move**: ending one engine's process and resuming the session in the other. Not a Handover.
- **Fallback**: today's Chat, which types into the terminal and reads its screen.

### MCP tasks in JSON tabs

Claude Code 2.1.333 enables server-side MCP tasks in the interactive CLI (`cli`). A JSON tab
(`sdk-cli`) holds the turn until a long call ends. Chat offers **Switch to the terminal** once
per tab if its loaded transcript has an MCP task, or when the model calls a server/tool pair
previously seen in a task record in any tab. Other tools on that server do not trigger it.
Dismiss the notice with ×; sending a message or waking the tab does not bring it back.
If a live JSON stream reports an MCP task launch (the tool result or an MCP `task_started`),
Switch withdraws the notice for every tab on that Claude Code version. The evidence is in memory only.

## 1. Is JSON mode more resistant to updates?

Yes, with limits. It does not remove the compatibility check. It changes what the check covers
and how a break shows.

### What becomes stable

- Today Chat depends on how Claude Code draws: glyphs, wording, row order, footers, timing. That
  is nobody's contract. It needs about 12,000 lines of screen reading, about 230 screen fixtures
  and 35 recorder scripts, and any release can change a drawing without notice.
- The stream is the Agent SDK's interface. The desktop app and every SDK program use it. Each CLI
  version has a typed description: `sdk.d.ts` of `@anthropic-ai/claude-agent-sdk`, whose
  `package.json` names its CLI version (checked: 0.3.334 has `claudeCodeVersion` 2.1.334).
- What Chat needs from it is small: about 14 message shapes and about 12 control requests.
- A break is explicit. An unknown request answers `{"subtype":"error","error_code":
  "unsupported_request"}` (seen). An unknown message type can be ignored. A missing field is a
  parse result, not a misread screen. So the JSON path can fail closed and say why.
- A break can be seen before any model call: two free name checks (below), and the version from
  `initialize` at start.

### What can still break

| Part | Why it can break | How it is covered |
| --- | --- | --- |
| Flags | `--permission-prompt-tool stdio` is hidden from `--help` (seen) and decides whether anything is asked at all. `--help` lists `--permission-prompts host`; whether that alone is enough is to record. `--verbose` is required for stream output. | Flag list built per version (`stream::flags_for`), each flag checked by the recorder; script `permission-allow` fails if no request arrives. |
| Internal names | Several things Chat needs are `@internal` and are not in `sdk.d.ts` (checked: `send_now`, `spare_background_tasks`, `command_lifecycle`, `session_title_changed`, the capability names). | The binary's schema text is scanned for them, and the stream recordings exercise them. Only requests the compat check exercised are sent. |
| Message fields | Fields can be renamed or moved. `system/init` repeats every turn (seen). | Tolerant parser, required fields named in one list, the two name checks. |
| Slash commands headless | Which commands run without a terminal is the CLI's choice per version. | The picker reads `init.slash_commands` and `terminal_slash_commands`; script `slash`. |
| Transcript format | Internal, as today. Same dependence in both engines. Stream runs write `entrypoint:"sdk-cli"` (seen). | The transcript checks of today, run against stream-written transcripts. |
| Behaviour of `-p` | Tool list, hooks, trust, queueing differ from interactive mode. | Stage 0 records them; they become compat facts. |

### How the compat check changes

1. **Name checks (new, free, first).** `crates/stream/used.txt` lists every name Chat depends on,
   in two parts. Public names must exist in `sdk.d.ts` of the SDK package whose
   `claudeCodeVersion` equals the CLI version. Internal names must exist as strings in the CLI's
   binary (they are plain text there; the probe's `scan.py` reads them). A missing name fails the
   version before any model call.
2. **Stream recordings (new).** `tools/screen-recorder` gets a `stream` subcommand. It needs no
   ConPTY: it spawns the CLI with pipes through the same launch code as Switch (the account's
   environment, every session variable removed), plays a script (`say`, `request`, `expect`,
   `answer`, `close`, `tscopy`) and writes the raw exchange. Scripts live in
   `tools/screen-recorder/stream/`, expectations in `tools/screen-recorder/stream/expect/`.
3. **The app's own parser reads them.** An ignored test `stream_compat` in `crates/stream`
   replays each raw exchange through `stream::Session` and checks the end state, as `cli_compat`
   (`VC/question/screens/compat.rs`) does for screens today. The recorder depends on the same
   crate, so the check and the app cannot drift apart.
4. **The transcript and flag checks stay** (`branch`, `fork`, `context`, `memory-write`,
   `config-list`, the `/config` key scan of `tools/cli-compat.ps1 -KeysOnly`). They run on
   transcripts a stream process wrote.
5. **Both sets run while the fallback exists.** The published list of passed versions
   (`claude-code-ok.txt`, TODO "Update Claude Code only to versions the compatibility check
   passed") names what passed per version, for example `2.1.340 json terminal`.
6. **Which pass lets Switch take a version.** While the default engine is the terminal: the
   terminal set, as today. Once the default is JSON: the JSON set plus the two terminal
   recordings `idle` and `input`, because terminal tabs keep that one screen read for sleep and
   for moving back (section 6). A version that passed these but not the rest of the terminal set
   is taken, and the fallback is not offered on it (the setting says why). See Q1.
7. **At run time.**
   - A stream process is asked `initialize` before the first message. It answers before any user
     message and costs nothing (seen: 0.45 s). The reply carries `claude_code_version`. A version
     that is not on the passed list starts the tab on the fallback with one notice, and nothing
     is sent to that process.
   - What Chat requires was proved by that version's compat pass. It is not checked again per
     process.
   - Optional features are gated on `capabilities` of the latest `system/init`. That message
     comes only after the first user message (seen), and the `initialize` reply lists other
     capabilities (seen: 8, none of them Chat's). So optional features are off until the first
     `init`.

"The same compatibility recordings" means: each behaviour the 35 scripts cover has a stream
script, or is listed in section 5 as dropped or terminal-only with its reason.

| Today's scripts | Stream scripts |
| --- | --- |
| idle, input, working, two, numbered-message, command-after | plain, two-turns, slash, slash-terminal-only |
| permission, deny, deny-mkdir, symlink-write, blocked, block-probe | permission-allow, permission-deny, permission-always, permission-two, blocked |
| question, form, preview, preview-form, review-named | question, question-multi, question-other, elicitation |
| plan | plan, reset-plan (approval with "clear context") |
| agent, agent-back-busy, agents-below | agent (task messages, `agent_id` on a request), stop-task, background |
| agent-message | none found: dropped (section 5) |
| queued, queued-text, queued-esc, queued-now | queue-mid-turn, queue-batch, send-now, stop-named, stop-spare, stop-queued, stop-asking, cancel-queued |
| rewind-send, rewind-task | rewind (if built, Q6), else terminal-only |
| panels | controls (`list_models`, `set_model`, `set_permission_mode`, `rename_session`) |
| branch, fork, context, memory-write, config-list | same names, stream transcripts |
| handover, long-paste | handover, long-message |
| shell-paste | shell (`!` under stream: to record) |
| (new) | resume, session-id, reset-clear, compact, hooks, exit, pidfile, move (stream to terminal and back), image, ultracode, wake-by-itself |

## 2. Process model per tab

One process per session, as today. A tab holds at most one of: a stream process, a terminal
process, nothing (asleep or moving).

### Launch

- `C/lib.rs` `Place` gets a third value: `Place::Stream` ("speaks stream-json over pipes; the
  window owns stdin and stdout").
- `C/launch.rs` gets `stream(launch: Launch, version: &Version) -> Launch`. It takes a launch
  built by the existing functions (new, `resume`, `fork`, `branch`) and:
  - sets `place = Place::Stream`;
  - puts first: `-p --input-format stream-json --output-format stream-json --verbose
    --permission-prompt-tool stdio`;
  - for a new session adds `--session-id <uuid>` (Switch makes the id; seen: honoured);
  - keeps `--resume <id>`, `--fork-session --session-id <id>`, `--settings`,
    `--append-system-prompt`, `--allowedTools`, `--model`, `--effort`, `--agent`, `--add-dir`,
    and `--permission-mode` for `acceptEdits`, `plan` and `auto` only. The default mode is passed
    by leaving the flag out: `--help` lists no `default` choice (seen), though
    `set_permission_mode` takes it;
  - removes a trailing `-- <prompt>` (the handover's first message goes to stdin instead) and
    returns it to the caller.
- Every flag in this list is checked per version by the recorder before `flags_for` uses it.
- Environment: exactly `C/launch.rs:33-62` (every `ANTHROPIC_*`, `CLAUDE_*`, `CLAUDECODE` removed,
  `CLAUDE_CONFIG_DIR` and the memory variable set). Not set: `TERM`,
  `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN`. `DISABLE_AUTO_COMPACT=1` is not set for a stream tab
  until Stage 5 (see "Auto handover" in section 5).
- Not passed: `--include-partial-messages` (volume, and it would make a second source of text),
  `--replay-user-messages` (echoes are not used, see section 3), `--prompt-suggestions` (only
  when Settings › Chat asks for suggestions, Q7; "Suggestions as built"), `--bare` (it skips hooks).
- `B/view/mod.rs:994` `session_launch()` accepts `Place::Stream` and reads the id from
  `--session-id` or `--resume`. `B/run.rs` refuses `Place::Stream` for an external terminal.
- The program must be the native `claude.exe` (`B/run.rs:173` `native_program`), so the child's
  pid is Claude Code itself.

### One handle for "the tab's program"

`tab.term.running()` is called 38 times in 23 files, and the memory trim takes its pid from
`term.pty.pid()` (`B/tab_memory.rs:186`). A stream tab has no terminal, so every one of these
would read "not running": no attention or toasts, no auto handover, no trim, agents shown under
an exited parent (`B/view/mod.rs:669`), the session not held by its tab (`B/termapp.rs:879`), and
no identity for rename, goals and handover (`B/resume_tabs.rs:612`).

- `Tab` gets `program()`, which answers `running()` and `pid()` for whichever engine the tab has.
- All 38 sites use it. `Term::running` stays only inside the terminal code and the shell panes
  (`B/term*.rs`, `B/panes.rs`). A test greps for `term.running()` outside them.
- This is built first in Stage 2, before any stream tab can open.

### Start

1. Spawn with three pipes and `CREATE_NO_WINDOW`, inside a Windows job object **without**
   kill-on-close. The job is only the exact list of what the tab started (for the memory trim and
   for cleaning up after a hang). Needs the `Win32_System_JobObjects` feature of `windows-sys`.
2. Send `initialize` with `perTaskStopAffordance: true` and nothing else. No dialog kinds, hooks
   or MCP servers are declared. The process emits nothing by itself before the first user message
   (seen), so this reply is how the tab knows it is up. It gives the version, command list, model
   list and current permission mode.
   The model chip follows `/model`'s reply ("Set model to …", a record whose content is a
   `<local-command-stdout>`), taken only after this process's first `system/init`. Whether a
   `--resume` replays older `/model` replies before that init is unchecked (not recorded); if it
   did, they are ignored, so they cannot beat the launch's model.
3. The tab shows "Starting Claude Code…" in the composer's notice until the reply. A message sent
   meanwhile waits in Chat (held, as a draft is held today) and goes out after the reply.
4. Start times: `initialize` answered in 0.45 s (seen). The first `system/init` after a message
   came 0.6 to 3 s later, and MCP servers were still `pending` in it (seen), so a first turn can
   run without their tools. To record: whether the terminal behaves the same. If not, an
   automatic first message (a handover's) waits until `mcp_status` shows no `pending` server, at
   most 10 s. A message the user typed is never held for this.
5. **When a process starts.** The tab that is shown starts its process when it opens. Tabs
   restored at Switch's start that are not shown open asleep and start when shown (the existing
   asleep state). With 5 saved tabs that is one process at start, not five. No key in the
   composer starts, checks or writes anything. See Q8.

### Identity

- New session: the id is chosen before the launch. Resume: the id is the argument. There is no
  "awaiting first transcript" state for a stream tab (`Identity::Awaiting`, `first_send_open`,
  `Queue.awaiting` are not used).
- Before the first send to a resumed session, Switch checks that `<id>.jsonl` exists. Control
  replies carry no `session_id` (seen: 0 of 18, the `initialize` reply included), so the first
  message goes out before the stream has named the session.
- Messages that carry `session_id` (every type but the control ones; seen) must name the tab's
  session. Another id, outside a reset, stops sending (`Reason::Identity`) and says so.
- **A reset changes the id, and the reset message does not name the new one.**
  `conversation_reset.new_conversation_id` is not the session id (seen: it named `f4c458ad…`; the
  next `system/init` and the transcript file were `c78ac01c…`, and the message right after the
  reset still carried the old id). Triggers are `clear`, `plan_mode_exit`, `fresh_session` and
  `onboarding` (schema), so approving a plan with "clear context" resets too.
  - On any `conversation_reset` the tab enters `Resetting`. Nothing is sent. Both the old id and
    a new one are accepted.
  - The next `system/init` gives the session id. If it differs from the old one, Switch checks
    the new transcript's `derived-from` record names the old id (seen for `clear`), then follows:
    the tab's id, the mark, the parent link and the saved tab are updated.
  - No `init` within 10 s, or a `derived-from` that names another session, or a new transcript
    that has had lines for 10 s without the record: `Reason::Identity`. (Review, 2026-12-03: that
    10 s counted from the reset, so a first message sent more than 10 s after `/clear` found the
    file just made and stopped the tab.)
  - A reset moves only a running session (idle, in a turn, asked, compacting). Starting, leaving
    or ended, the phase stays; a new id that follows is then another session's (review,
    2026-12-03: a leaving tab turned into one that lost its identity 10 s later).
  - This replaces following the live record (`B/view/mod.rs:261-292`, `B/resume_tabs.rs:482-520`)
    and is built in Stage 2, because a typed `/clear` already resets.
- `identify_tabs` (`B/resume_tabs.rs:482`) does two more things that the stream path keeps: it
  writes the verified owner record (`record_verified_owner`) once the first `init` names the
  expected id, and it links a reset's new session to its parent (`marks.set_parent`).
- The transcript path is not sent. It is `<projects>/<folder name>/<id>.jsonl`, known from the id
  (seen; the file appears with the first message). The pane opens that path directly instead of
  probing the folder (`Source::Discover`, `B/view/model.rs:36-120`).

### Running marks and the safeguard

- A session open in a tab counts as running at once (DESIGN "The safeguard, for tabs"). That rule
  does not need `sessions/<pid>.json` and stays.
- Whether a stream process writes `sessions/<pid>.json` is **to record**. If it does not, other
  windows and `running::find` (`C/launch.rs:153`) cannot see it. Then Switch writes its own
  holder record per stream session (pid, start time, session id) in its data folder, and
  `C/running.rs` reads those too.

### The session list

Transcript rows of a stream run carry `entrypoint:"sdk-cli"` (seen). `C/sessions.rs:233` sets
`Session.worker` from the first `entrypoint`, and four filters hide a worker
(`B/list/grouping.rs:312`, `B/recent_folders.rs:137`, `B/session_marks.rs:41`,
`B/archive.rs:237`). A session born in a stream tab keeps that first row after a move. Fix,
needed before the first JSON tab ships:

- `C/marks.rs` gets a mark "opened in a tab by Switch", set at launch (the id is known up front)
  and at each reset. It is applied once, where the session list is joined with the marks, so
  `Session.worker` is already false at all four filters. Test: a stream-born session is listed
  before and after a move.
- While the marks file cannot be written (`marks_read_only`), tabs start on the fallback.
- Rejected: setting `CLAUDE_CODE_ENTRYPOINT=cli`. It would tell Claude Code something false, and
  it does not work: the probe inherited exactly that value and its transcripts still say
  `sdk-cli` (seen).

### Ending, sleep and wake

- **Clean end:** close stdin. Claude Code is expected to finish what is in flight, end its own
  MCP servers and shells, and exit. Wait up to 8 s. No `/exit` is typed, so no `/exit` record
  lands in the transcript. All of this is **to record** (exit code, time, what is left running,
  whether the SessionEnd hook runs); the probe's one attempt closed stdin after the turn had
  ended.
- **What a tab's end may take with it.** Today it ends "the program and what shares its console:
  MCP servers, shells" (DESIGN "Idle tabs and memory"). A program a tool started with its own
  window (an app under test, a browser) keeps running. A stream tab keeps that rule:
  - After a clean exit Switch ends nothing else.
  - If Claude Code has not gone after the wait, or the tab is closed on a hang, Switch ends
    Claude Code's process and then the job's remaining processes that have no window. It never
    ends one with a window, nor a tree that holds one (as built: "Decided while building", "What
    a hang's end may take, made safe").
  - **Quitting Switch** ends every JSON tab as a closed tab's (Stop, deny what is asked, close
    stdin, the hang rule after 8 s). The window closes first; Switch's process then waits for
    those ends, at most 12 s, before it goes (review, 2026-12-03: the end threads died with Switch,
    so a Claude Code held by a background shell or an unanswered request stayed running unseen,
    its session still "running"). The job still has no kill-on-close: a program with its own
    window outlives Switch as it outlives a closed tab. The saved tabs, written before those
    ends, keep the user's messages Claude Code had not taken (held while starting, queued;
    `Session::untaken`) as drafts waiting apart before the box's own (`Draft::unsent`), as the
    terminal path keeps its unsent drafts: the Stop that ends the tab cancels them and its reply
    is never read (review 2, 2026-12-03). They come back as unsent drafts, never sent by
    themselves; one a turn took in the moment between the save and the Stop comes back too, and
    is then in the conversation and in the box. **Closing a tab** that holds one asks first,
    even when its process has not started, and says it is not sent: the tab and its box go.
  - If Switch itself dies, the pipes close and Claude Code leaves by the clean end, except with a
    background shell or an unanswered request (Stage 0, item 12). Nothing ends those then.
  - To record first: what each kind of end leaves running in both engines, so the two can be
    compared.
- **Closing a tab** asks while a turn or background work runs, as today (`ask_close_tab`). On
  yes: `interrupt`, close stdin, the wait, then the hang rule above.
- **Exit status** comes from the child. "[ended with code N]" becomes a line in the composer's
  notice with "Start again" (a resume).
- **Sleep** (`B/tab_memory.rs`): `sleep_hold` loses its screen part ("input line visibly empty";
  there is no input line). All other holds stay and are checked from the stream state and the
  transcript. Leaving is the clean end above (`finish_leaving` gets a stream branch).
- **Wake** (`wake_tab`, `relaunch_tab` at `B/termapp.rs:165`): `--resume <id>` with the stream
  flags. Draft and layout are carried over as today.
- **Free the memory** (working-set trim): the same trim, with the pid from `Tab::program()`. The
  memory of an idle stream process and its tree is to record (680-950 MB is the terminal's
  figure).
- A stream tab has no ConPTY, no terminal screen and no scrollback. `Tab::term` (`B/tabs.rs:79`,
  not optional) holds `Term::empty` for it, and `Tab` gets `stream: Option<StreamTab>` (the child
  and its `stream::Session`).

### Terminal view and Chat together

Rule: **the layout decides the engine.** Chat layout means a stream process. Terminal layout
means a terminal process. Never both. (With the setting on "Through the terminal", section 7,
everything stays as today and this rule does not apply.)

A move is a sleep followed by a wake in the other engine:

1. The user picks the other layout (palette, F6 after the palette, "Open in terminal" on a card
   or notice).
2. Switch checks that the session is at rest: no turn, nothing asked, nothing queued, no goal
   about to send, no handover being written, and **no background work** (shell, subagent, MCP
   task, workflow, scheduled wake-up, cron, monitor). If not, it does not move. The notice names
   the reason ("A background shell is still running") and offers nothing that would end it.
3. Clean end of the old process. Wait until it is gone (and its live record, if it wrote one).
4. Start the other engine with `--resume <id>` through the launch reservation, as a wake does.

The 20-second guard: `resume` refuses a session whose launch history is younger than 20 s
(`C/launch.rs:156`, `JUST_LAUNCHED_MS`), and a wake goes through it (`B/tab_memory.rs:420`). A
move right after opening a tab, or back within 20 s, would say "opened a moment ago". So `resume`
gets a caller's statement "I ended this session's process myself and saw it gone", used by the
move only, under the same reservation lock. With it the 20-second check is skipped; the running
check is not. Test: moves under 20 s in both directions.

What the user sees: the conversation stays on screen (it is read from the transcript file). The
composer shows "Moving this session to the terminal…" for a few seconds, then the terminal is
there. The draft stays. Split shell panes stay.

What is carried over, because a stream tab knows these exactly: model (`--model`), effort
(`--effort`), permission mode (as in "Launch"), added folders (`--add-dir`). Not carried: "allow
for this session" answers (more prompts, never fewer), background work (which is why the move
waits for it).

From terminal to Chat the same checks run with today's terminal facts, and the process leaves by
the existing `/exit` path (`VC/goal.rs:756-860`). Model, effort and mode are carried only where
today's code knows them.

Cost to tell the owner: the two engines may not share a prompt cache (their tool lists differ:
seen that the permission flag adds `AskUserQuestion` and `EnterPlanMode`). The first request
after a move may re-read the conversation at full price. **To record** (`result.usage` on the
first turn after a move).

Also **to record**, and the move depends on it: an `sdk-cli` session resumed by the interactive
CLI with `--resume <id>`, and the reverse.

### Trust

`-p` skips the "trust this folder" dialog (`--help`). A stream tab must not make a folder trusted
by accident.

- A stream process is started in a folder only if Claude Code already trusts it, or the user
  answered Switch's own question for it ("Start Claude Code in this folder? Its project settings,
  hooks and MCP servers will run."). The answer is kept in Switch's settings.
- Claude Code's trust key is the canonical git root when the folder is inside a repository
  (schema). So Switch resolves the repository root first and looks that up in the account's
  `.claude.json`. The exact key, worktrees included, is to record.
- Switch never writes Claude Code's trust record and never sends `workspaceTrust` at
  `initialize`. If the record cannot be read, Switch asks. See Q3.

## 3. The protocol layer

A new crate, `crates/stream` (package `claude-switch-stream`), with no dependence on the window
or on `claude-switch-core`. The recorder and the app both use it. Dependencies: `serde_json`
(with `raw_value`), `windows-sys`.

```
crates/stream/
  src/lib.rs        what was checked, per version
  src/wire.rs       Incoming, Outgoing, parse(), encode()
  src/session.rs    Session: the state machine, no I/O
  src/child.rs      Child: process, pipes, threads, job object
  src/caps.rs       Version, Caps, flags_for(), what needs what
  src/log.rs        the protocol log
  src/fake.rs       Fake: a Link that replays a fixture (tests)
  src/bin/fake-claude.rs   replays a fixture over real pipes (feature "fake", never packaged)
  used.txt          every name Chat depends on: public, internal
  fixtures/<version>/<script>.jsonl and .stdin.jsonl
```

### Wire types

Parsed by hand from `serde_json::Value`, as the rest of the repo does. Tolerant by rule:

- Unknown `type` or `subtype` of a message: `Incoming::Unknown`, ignored, logged once per name.
- A `control_request` from the CLI is never ignored: it waits for an answer (see below).
- Unknown fields: ignored.
- A known type with a field Chat needs missing or of the wrong kind: `Incoming::Malformed`. The
  state machine treats it as "something happened that I could not read" and never as good news.
- Key order means nothing (`result` does not start with `type`; seen).

```rust
pub enum Incoming {
    Init(Init),                 // system/init: session_id, model, permissionMode, slash_commands,
                                // terminal_slash_commands, capabilities, mcp_servers. Every turn.
    Status(Status),             // system/status: requesting | compacting | none, permissionMode
    Assistant(Note),            // message id, parent_tool_use_id, block kinds, user_message_uuid
    User(UserNote),             // tool results, local command output: pokes the reader only
    Result(TurnResult),         // subtype, is_error, terminal_reason, user_message_uuids,
                                // queued_turn_count
    Reset { trigger: Option<String>, clear_uuid: Option<String> },   // conversation_reset
    Lifecycle { uuid: String, state: SendState },                    // command_lifecycle
    Compacted, TitleChanged(String), TasksChanged, Task(TaskNote),
    PermissionDenied(Denied), ApiRetry { attempt: u32 },
    RateLimit { rejected_until }, // rate_limit_event: the reset when `rejected`
    Quiet,                      // thinking_tokens, keep_alive
    Ask(Ask),                   // control_request can_use_tool
    Request { request_id: String, subtype: String, server: Option<String> },
                                // any other control_request from the CLI
    CancelAsk { request_id: String },       // control_cancel_request
    Reply(Reply),               // control_response to a request of ours: Ok(Value) | Err{code}
    Unknown { name: String },
    Malformed { name: String, why: &'static str },
}

pub struct Ask {
    pub request_id: String,
    pub tool: String, pub display: Option<String>, pub title: Option<String>,
    pub input: Box<RawValue>,   // kept as received; sent back unchanged
    pub tool_use_id: Option<String>, pub description: Option<String>,
    pub suggestions: Vec<Suggestion>, pub blocked_path: Option<String>,
    pub agent_id: Option<String>, pub needs_user: bool, pub reason: Option<String>,
}
pub enum Suggestion { SetMode { mode, destination, raw }, AddRules { rules, destination, raw },
                      Other { raw } }   // raw is echoed back; Other is never offered

pub enum Outgoing {
    Say { uuid: String, content: Content },           // a user message; Chat makes the uuid
    Request { request_id: String, body: Request },
        // Initialize, Stop { turn: Vec<uuid>, spare_background, cancel_queued },
        // SendNow { message_uuid }, CancelMessage { uuid }, StopTask,
        // BackgroundTasks { tool_use_id }, SetPermissionMode, SetModel, RenameSession,
        // ListModels, McpStatus
    Answer { request_id: String, answer: Answer },    // control_response to an Ask
    Refuse { request_id: String, how: Refusal },      // to a Request Chat cannot handle
}
pub enum Answer { Allow { input: Box<RawValue>, grant: Vec<Box<RawValue>> },
                  Deny { message: String, interrupt: bool } }
pub enum Refusal { Decline, Unsupported }
```

`encode()` writes one line. Text is sent as given: no trimming, no added words.

**Requests from the CLI other than `can_use_tool`** (schema):

- `elicitation` (an MCP server asks the user something): answered with decline at once, with a
  notice naming the server. A card with the form is not built at first. Left unanswered it would
  hold the tool call and the turn.
- `request_user_dialog`: never answered and its kinds never declared at `initialize`. The schema
  says an undeclared kind is not sent, and that an error reply to one is discarded.
- `hook_callback`, `mcp_message`: not expected, because Chat registers no hooks and hosts no MCP
  server. Like any other subtype: answered with an `unsupported` error, logged once, and the
  notice says "Claude Code asked something Chat cannot answer" with Stop and "Open in terminal".

### The state machine

`Session` is pure: it takes `Incoming` values and the host's commands, and holds `State`. All of
Chat's "may I send, what is asked, what runs" comes from it. It is tested from fixtures alone.

```rust
pub struct State {
    pub phase: Phase,   // Starting | Idle | Turn | Asking | Compacting | Resetting | Leaving
                        // | Ended(Exit)
    pub session: Option<String>,
    pub model: Option<String>, pub mode: Option<Mode>, pub effort: Option<String>,
    pub asks: VecDeque<Ask>,    // pending, oldest first
    pub sent: Vec<Sent>,        // our messages not finished: uuid, Written | Queued | Started
    pub turn: Option<Turn>,     // the open turn: the uuids it answers, when it began
    pub stopping: bool,
    pub version: Option<Version>, pub caps: Caps,
}
```

Rules it holds:

- **Sends are closed by name, never counted.** Every message Chat writes has a uuid. It stays in
  `sent` until a `result` lists it in `user_message_uuids`, a `command_lifecycle` frame ends it
  (`completed`, `cancelled`, `discarded`, `refused`), or a Stop's reply lists it as cancelled.
  Reason: messages sent close together run as one turn (schema), so there is not one `result` per
  message. Echoes are not used: local command output carries `isReplay` too (seen).
  `command_lifecycle` is not in `sdk.d.ts`; the result's list is. Both are to record, and so is
  a send during a turn: the probe's queue run sent its second message after the first had ended.
- A turn is open from its first frame (`init`, `status`, `assistant`) until its `result`. `init`
  is a refresh of facts, not a start signal for the process.
- A turn can start without a message from Chat (a background task reports, a scheduled wake-up).
- **At rest** means: no open turn, nothing in `sent`, nothing asked, phase `Idle`. Sleep, move,
  auto handover and goals wait for it.
- A message still in `sent` 30 s after it was written and after the last line (a keep-alive
  counts: the reader drops it but notes when it came), with no turn open, is shown as "Claude
  Code did not confirm this message". (Review, 2026-12-02: it counted from the last line before
  the send, so a message sent after 30 s of quiet was reported at once.) The tab stays not at rest, so nothing automatic runs, until
  the user dismisses the line.
- An `Ask` moves the phase to `Asking` until it is answered or cancelled. No answer means the
  tool does not run.
- **No stale asks.** A `result`, a Stop's reply and a reset drop the asks of the main
  conversation. A Stop's reply drops only the asks of the turn it stopped: those asked when it was
  sent and those that came while that turn ran (review, 2026-12-03: a reply that came late, after
  the next turn had asked something, dropped that request unanswered). A request that comes while
  a Stop is on its way is named on the newest Stop only, never on an older one kept for its late
  reply (review 2, 2026-12-03). An ask from a background agent (`agent_id`) stays until answered or cancelled.
  The process ending drops all. A click on a dropped ask sends nothing. To record: whether the
  CLI sends `control_cancel_request` in these cases itself.
- A reset follows "Identity" in section 2.
- A request of ours without a reply within its time (5 s; `interrupt` 10 s) is reported once and
  is not repeated by itself. A reply that comes later is still matched to it (as built:
  "Decided while building").
- `Malformed` on a `can_use_tool`: with a `request_id` the card offers only Deny and "Open in
  terminal"; without one the notice says Claude Code asked something Chat could not read. A line
  over the cap keeps its first and last 64 KiB, so a request's id is still found there (a
  permission request is then denied-only, another request refused). Only the line's own keys
  count: the head is read from the line's start and the tail back from its end, each with its
  depth, so a `request_id` (or `subtype`) inside a tool's input is never taken for the
  request's; two different ids, or a tail that is not the end of an object, give no id and the
  notice (review 2, 2026-12-03). A `result` Chat cannot read still ends the turn, as an error,
  with the notice (review, 2026-12-03: these had no card and no word, and the turn waited), and
  closes the messages that turn took (named by its `init` or started), so the tab can rest
  again; a queued one waits for its own turn (review 2, 2026-12-03: the tab never rested again).
- **The process's end gives back what Claude Code had not taken** (review, 2026-12-03): the
  messages held while starting, and those written but not started by a turn (queued, or not
  confirmed yet), go back into the box before any draft, as a Stop's cancelled ones do. A message a
  turn started with is in the conversation already; Switch's own (a goal's reminder, a handover's
  step) are not the user's. Their bubbles go. The end is taken only once the reader reached the end
  of stdout, so the lines written just before the exit (an `init` naming the message, its
  `result`) are read first; a program the process started can hold stdout open, so after 2 s the
  end is taken anyway (second review, 2026-12-03: a message Claude Code had taken came back).
- **Switch's own messages are never given back**, by a Stop, a refused version or the end, and
  their bubbles offer no Cancel or Send now (second review, 2026-12-03). A slash command not
  typed in the box (a chip's Clear or Compact, the effort menu's `/effort <level>`, a menu's
  command) is one of them (review 2, 2026-12-03: put back before the draft, the two went as one
  slash line).
- **After `initialize` got no answer in its time** a Send is refused with its reason and the text
  stays in the box (before, later Sends were held with no word). A late answer still starts the
  tab.
- **A launch's first message (a handover's) goes first**, then what the user typed while the
  process started.

### The child

- A reader thread reads stdout line by line, parses, and hands `Incoming` to a channel.
- It wakes the window only for lines that can change what is shown: requests, replies, `result`,
  resets, task and title changes, a `status` or `init` that differs from the last one. `Quiet`
  lines and repeated `init`s wake nothing (`thinking_tokens` arrive about every 100 ms; seen).
  `assistant` and `user` lines only ask the transcript reader to read. Wakes are coalesced: one
  pending wake at a time, however many lines arrived.
- A writer thread owns stdin and a queue. The window thread never blocks on a pipe.
- stderr goes to a ring of 64 KiB. It is shown only when the process ends badly, and never
  logged.
- Line cap: 64 MiB (a `Write` request holds the whole file). A longer line is skipped to its end
  and reported as `Malformed { why: "too large" }`. After parsing, only `Ask.input` is kept, and
  only until it is answered.
- `leave()` closes stdin; `kill()` follows the hang rule of section 2. `kill()` never waits on the
  window's thread: it asks the process to end and leaves the rest (waiting for it, the windowless
  programs) to a thread of its own; the thread that ends a closed tab waits (`kill_and_wait`). The
  hang rule asks it once per tab, not on every look while the process is still going.
- A thread waits on the process itself and wakes the window when it ends (review, 2026-12-03): the
  end of stdout can come before the process is gone, or never (a program it started holds the
  pipe), and a tab at rest looked at nothing by itself, so a Send went to a dead pipe.
- The reader gives its line buffer back after a line over 1 MiB, and hands each line over with
  its size for the protocol log.

```rust
pub trait Link {                 // what a tab holds; Child and Fake implement it
    fn send(&self, out: Outgoing);
    fn drain(&self) -> Vec<Incoming>;
    fn pid(&self) -> Option<u32>;
    fn running(&self) -> bool;
    fn leave(&self); fn kill(&self);
}
```

### Version gates

At initialization, Switch checks the version the stream process reports. It accepts versions
covered by the bundled recordings (`caps::RECORDED`) and versions on the updater's published
passed list. A withdrawal overrides both. Switch also reads the remembered list for its configured
source when startup updates are off; with updates off that list has no age limit for JSON
acceptance (it is trusted until a later lookup replaces it). The list is read again once before a
version is refused (that read can only turn "not checked yet" into a pass; a withdrawal in either
list is final), and again whenever the configured update address changes, also by another window's
save (a list remembered from another address never counts). The compatibility workflow publishes a pass only after the
terminal screens, protocol names and JSON recording replays all pass in a full run.

If the version is unknown or withdrawn, Switch returns queued text to the composer, closes the
stream and explains how to reopen the session in terminal mode. With the start-up update
off (Settings › Claude Code › Updates, DESIGN.md "With the start-up update off: the installed
version") nothing is refused but a version not reported at all: an unchecked or withdrawn version
runs, and is said once.

Besides the gate above (in the app's `cc_update.rs`), `caps.rs` holds the version-dependent code: the flag list (`flags_for`), and which optional
feature needs which capability of the latest `system/init` (`interrupt_send_now_v1` for Send now,
`interrupt_cancel_queued_v1` for Stop with the queue, `msg_lifecycle_v1`,
`ask_user_question_unanswered_v1`, others as found). A feature whose capability is missing, or
before the first `init`, is switched off in the UI with its reason.

### The protocol log

Per tab, the last 200 lines: direction, type, subtype, request id, byte count. Never content,
never a `get_settings` reply (it holds the user's settings; Chat does not send that request).
"Copy protocol log" in the tab's menu replaces `VC/screen_report.rs`.

### Typing stays smooth

JSON mode does not fix slow typing by itself. The cause is not measured yet (TODO, "Typing is
very slow"), and the fallback and the terminal view keep it. That fix is its own work and comes
first. What this design must guarantee is that a stream tab adds nothing to a key's path:

- A key in the composer touches the field only. It reads no stream state, sends no request and
  writes no pipe. Chat does not send the CLI's typing notice.
- A stream tab runs none of the terminal code on a tick (section 4).
- Stream lines reach the window as coalesced wakes, and most lines wake nothing ("The child").
- The JSON of a message is built when Send is pressed, and handed to the writer thread.
- Test: the time from a key to the field's repaint, measured while `fake-claude` floods a stream
  tab (1,000 lines a second, a 5 MB request among them) and the machine is under load. It must
  not be worse than with no stream running. A call counter alone would show nothing about delay.
  Measured: "Typing under a stream flood (measured)".

## 4. Where Chat's code changes

Stream tabs branch off per tab, before any terminal code, not inside the gate:

- `chat_input_tick` (`VC/input.rs:248`) first runs `drain_stream_tabs`: every stream tab, shown
  or hidden, drains its link, feeds its `Session`, and updates its cards and attention. Hidden
  tabs are skipped by today's loop (`VC/input.rs:338`), so this cannot live there.
- `progress_chat_tabs_with_reader` (`VC/input.rs:325`) skips a stream tab at the top of its loop.
  So none of the screen reads run for it (`make_room`, `observe_cli`, `read_next_prompt`,
  `sync_question`, `listed_agents`, `screen_idle`, `screen_asks`, `reconcile_queued`,
  `screen_context`, `terminal_card`), nor `advance_submission_in_tab`, which writes to the
  terminal.
- The other ticks there (`handover_reads_tick`, `cli_rename_tick`, `in_place_tick_in`,
  `goal_tick`, `rollover_ask_tick`) skip stream tabs until the stage that builds their stream
  branch.
- `decision` (`B/view/chat.rs:850`) has 22 call sites. They go through one accessor that answers
  from `State` for a stream tab. The terminal code below it is not touched while the fallback
  exists.
- A stream tab sets no poll timers (`SUBMISSION_POLL`, the settle wake). It wakes on stream
  lines and on its own request timeouts.
- `VC/stream.rs` (new): send, stop, cards from an `Ask`, the notice lines, attention facts.
- `Reason` (`B/view/chat.rs:64-120`) for a stream tab uses `Identity`, `Ended`, `Question`,
  `Approval` and three new ones, `Starting`, `Moving` and `Resetting`.
- The conversation stays the transcript's. Item ids stay byte offsets (`ItemId`). The stream never
  creates an item. It only says what is happening now, and pokes the reader to read at once
  (`B/view/model.rs` worker) on `assistant`, `user` and `result`.

## 5. Every Chat feature

Kept = works as now for the user. Replaced = same feature, new mechanism. Dropped = gone in a
stream tab, with what the user loses.

| Feature | Verdict | In a stream tab |
| --- | --- | --- |
| Send | Replaced | One `user` line with the composer's text and a uuid. Removed: the gate's quiet time, paste encoding, echo and line waits (`VC/submission.rs` `message_bytes`, `finish`, `Staging`). Refused only for: starting, moving, resetting, ended, identity, something asked. |
| File chips, rich paste, drafts, recall | Kept | Local to Chat. File paths go as the same text as today. Whether `@path` expands under stream: to record. |
| Pictures | Replaced | An image content block in the same message (type exists; to record, with size limits Switch must enforce). The Alt+V handoff and clipboard backup and restore are not needed. Built in Stage 4; until then a stream tab says pictures need the terminal. |
| Queue (send while a turn runs) | Replaced | The message is written at once and Claude Code queues it (schema; to record). Messages sent close together may run as one turn. The "Queue" pill stays. Bubbles come from `State.sent`, by uuid, not from the screen. |
| Send now | Replaced or dropped | `interrupt` with `send_now: true` and `message_uuid` (schema, `@internal`), only while `interrupt_send_now_v1` is listed. Its reply says what happened. `priority: "now"` on a message is something else: it stops the turn. If the recording fails, Send now is dropped: the user loses "join the running turn". |
| Cancel a queued message | Replaced | `cancel_async_message` by uuid (to record); the text goes back into the composer. Replaces "Press up to edit". |
| Stop | Replaced | `interrupt` that names its turn (`for_user_message_uuids`: the message that opened it), so a Stop cannot hit the next turn, and with `spare_background_tasks: true`. A plain interrupt ends running background agents and workflows unless the client declared `perTaskStopAffordance` (schema); Chat does both, so Stop ends only the turn and each task has its own stop. To record against the terminal's Esc. Q10. The reply comes before the turn's `result` (seen); the button reads "Stopping…" until the `result`. Queued messages run next, as Esc does today (Q9). The interrupted prompt stays in the transcript with "[Request interrupted by user]"; it is not put back into the box (recall has it). |
| Take-backs, Press Enter, `/clear` and `/rename` withdrawal | Dropped (not needed) | There is no CLI input line to undo. Nothing lost. |
| Permission cards | Replaced | Built from the `Ask`: tool, input, description, blocked path, reason, agent. Allow sends the input back unchanged. Each `permission_suggestions` entry Chat understands is its own button with its scope in words; one it does not understand is not offered. Several requests queue as cards, each answered by its own `request_id`. A click names the request; a cancelled or dropped request ignores it. Removed: tall-prompt handling, "two identical prompts", the symlink row parse. |
| Deny | Replaced, open | A deny must carry a `message` (schema), and the stream gives no sentence of the CLI's own. So plain Deny needs a text the user did not write: Q11. Deny with text sends the user's text. `interrupt` true or false: to record against the terminal's "No", which stops the turn. |
| Questions (AskUserQuestion) | Replaced | Arrive as an `Ask` with the questions (seen). The card UI of today (`VC/question/preview.rs`, `QuestionOption`) is kept. The answer is `updatedInput` with `answers` (seen for one choice; several choices and free text: to record). The key-by-key form driver is removed. |
| A question from an MCP server (elicitation) | Dropped at first | Declined at once with a notice (section 3). The user loses answering it in Chat. |
| Plan approval | Replaced | Expected as an `Ask` for `ExitPlanMode` (to record). Approve, or keep planning with text. Approving with "clear context" resets the conversation and changes the session id (schema): the reset rule of section 2 follows it. How that choice is given in the answer: to record. |
| Denied calls | Kept | Transcript `toolDenialKind` if stream runs write it (to record), else the stream's `permission_denied` and `tool_result_meta`. |
| `/permissions` "Recently blocked", retry of a blocked call | Dropped | No equivalent found. The user loses allowing a blocked auto-mode call from Chat; it needs the terminal. |
| Slash commands | Replaced | Sent as message text; they run in the CLI (seen: `/context`, `/model`, `/compact`, `/clear`). The picker lists `init.slash_commands` of the running version instead of the fixed table (`VC/commands.rs`, `builtins.txt`). "Needs the terminal", with the move offered, comes from the CLI's lists: a name in `terminal_slash_commands` (seen: doctor, color, focus, reload-plugins), or a built-in that this version does not list at all (seen missing: `/rewind`, `/login`, `/resume`, `/theme`, `/vim`, `/plan`); typed anyway, the CLI answers "isn't available in this environment". Since 2026-12-03 Switch handles those itself: `/plan` by request, the others refused with what to use instead (section "Decided while building", slash commands). Switch's own `/config` page is unaffected. |
| `!` shell mode | Unknown | To record. If absent: dropped; the user loses "the output goes into the conversation" and uses a shell pane. |
| Model chip | Replaced | `set_model` (seen), choices from `list_models` (seen). Chat's own menu replaces the CLI's picker. The model shown comes from the reply and `init`. |
| Effort chip | Replaced | `/effort <level>` as text (marked headless-capable; to record), levels from `list_models`. Starting effort (`VC/effort.rs`) kept. |
| Permission mode chip | Replaced | `set_permission_mode` (seen); the mode shown comes from `system/status` and `init`. Shift+Tab reading removed. |
| Ultracode | Kept | The same one line is appended to the message text when the switch is on, and nothing else, ever. Whether the keyword acts under stream is to record. If it does not: the switch is shown as unavailable in a stream tab, with the reason. No other word is tried in its place without the owner. |
| Goal kept by Switch | Kept | `C/goal.rs` unchanged. The status line is read from the transcript's final answer as now. `VC/goal.rs` takes "at rest" from `State` instead of the screen. |
| Agents, workflows, background shells, tasks | Kept | From the transcript and side files as now. The screen's agent list override (`listed_agents`) is removed; `task_*` and `background_tasks_changed` only poke the readers. |
| Stop a background shell or agent | Replaced | `stop_task` (to record). Built with Stop in Stage 2, because Stop no longer ends them. |
| "Run in background" | Replaced | `background_tasks` with the call's `tool_use_id`: "the control-request equivalent of pressing Ctrl+B" (schema; to record). |
| Message to a subagent | Dropped | No equivalent found (`VC/question/agent_send.rs`). Needs the terminal, and the move refuses while an agent runs, so in practice it is lost. Q5. |
| Rewind | Replaced (built) | `/rewind` is not listed headless. "Rewind to here…" on a prompt, at rest only: `rewind_files` (a dry run, then the files) and `rewind_conversation` in the running process, with Claude Code's own choices. See "Rewind as built". Branch (`C/branch.rs`) stays. |
| Rename | Replaced | `rename_session` (seen) and `session_title_changed`. `VC/rename.rs`'s typed `/rename` staging is removed. |
| Compact chip, Clear chip | Kept | `/compact` and `/clear` as text, with today's confirm dialogs. Compacting is shown from `system/status`. `/clear` resets (section 2). |
| Handover into a new tab | Kept | Summary building and the pipe (`B/handover_pipe.rs`, `B/compact_open.rs`) unchanged. The first message goes to stdin instead of argv. `--allowedTools=Read(<file>)` and `--agent` stay flags. |
| Handover in place | Replaced | `/clear` with a uuid; the reset that names that uuid; the next `init` gives the new session and its transcript confirms the parent; then the first message. The Clear, Follow, Prompt, Sending stages of `B/handover_in_place.rs` shrink to these exact steps. The one authorized Read of the handover file is answered by the same authorization as today: the `Ask` must be `Read` of exactly that file, once, in that turn; anything else is shown to the user. The handover skill as text (`/switch-handover:switch-compact`): to record. |
| Auto handover | Kept, from Stage 5 | The watcher only sees `term.running()` tabs today (`B/auto_handover.rs:1272`). Until Stage 5 a stream tab is started without `DISABLE_AUTO_COMPACT`, so Claude Code compacts by itself and the tab cannot run into the context limit; the setting's page says auto handover does not cover JSON tabs yet. From Stage 5: the variable, the transcript sample, the threshold and the rollover hint files as now. A new-process handover waits for background work. In-place handover follows the 2026-12-03 decision in DESIGN.md. Whether hooks from `--settings` run under `-p`: to record (`--include-hook-events` shows it). |
| Usage popup and warnings | Kept | Separate OAuth read. `result.usage` is ignored; `rate_limit_event` is read only for a `rejected` status's `resetsAt`, the reset the continue after a usage limit waits for (DESIGN.md, "Continue after a usage limit"). Claude Code's own `autoContinueAtUsageLimit` is described for the interactive limit dialog; in 2.1.335's binary its continue is armed only by the interactive screen (a component of the terminal UI subscribes to the limit), so a `-p` stream run never continues by itself (checked from the strings, 2026-12-04; not seen live) and a JSON tab does not stand down for it: Switch's continue goes, and a turn Claude Code started first ends the stop. |
| Context chip | Kept | From the transcript as now; `/context` as text for the table. |
| Working line | Replaced | "Working" with time counted from the turn's start, "Retrying (n)" from `api_retry`, "Compacting". Lost: the CLI's own word and its token count. |
| Next-prompt suggestion | Replaced (built, off by default) | A setting (Q7): with it on, `--prompt-suggestions`, and each `prompt_suggestion` is the terminal path's next-prompt chip under the empty box (Tab or a click fills the box; never sent). See "Suggestions as built". |
| Attention, toasts, tray | Replaced inputs | A request arriving (a declined MCP question too), a turn's `result`, the process ending. Exact, and the same for hidden tabs. BEL and `screen_permission_prompt` (`B/attention.rs`) are not used. Toast, mark and tray kept. |
| Terminal drawer, "Answer in terminal", terminal card, find, selection | Dropped in Chat | There is no terminal behind a stream tab. "Open in terminal" is the move. Shell panes stay. |
| Sign-in | Kept | `claude auth login` stays its own terminal tab. An `auth_status` or sign-in error in the stream offers it. |

## 6. Retiring the fallback

The fallback stays until the JSON path passed the recordings of section 1 on the current version
and the owner has used it as the default for a release.

**Deleted then:**

- The gate and its screen facts: `B/view/chat.rs` `Signals`, `assess`, `decision`, `screen_idle`,
  `screen_resting`, `settle`, `screen_asks`, QUIET, TOOL_WAIT, SENT_WAIT, and the `Reason`s Bell,
  Slash, QuestionTerminal, BlockedFooter, ShortTerminal, Tool, Menu.
- Typing and undoing: `VC/submission.rs` (`blocked`, `write`, `message_bytes`, `finish`, echo and
  line waits, `take_back`, `follow_owned`, `watch_unseen`, `clear_recovery`, `retry_enter`,
  `busy_title`), `VC/submission/stages.rs`, `VC/submission/screen.rs`,
  `VC/submission/report.rs`, `VC/submission/mode.rs`, `VC/queued.rs`.
- Screen reading: `VC/question/screens.rs` with `screens/compat.rs` and `recorded.rs`,
  `question/cards.rs`'s screen half, `prompt.rs`, `blocked.rs`, `background.rs`, `agent_send.rs`,
  `rewind.rs`, the key drivers in `VC/question.rs`, `VC/terminal_card.rs`,
  `VC/screen_context.rs`, `VC/screen_report.rs`, `VC/popups.rs` `read_next_prompt`, the screen
  part of `B/view/working.rs`, `B/view/shells.rs`'s key, `B/attention.rs`'s bell and screen
  prompt.
- The picture handoff: the backup, Alt+V and restore parts of `VC/clipboard*` and `budget.rs`.
- Most of `VC/in_place.rs` and `B/handover_in_place.rs` (the typed `/clear`, the follow, the
  recovery), most of `VC/rename.rs`.
- The live-record identity path for Chat (`live_id`, `follow`, `Identity::Awaiting`,
  `Source::Discover`).
- About 230 screen fixtures, the screen scripts and expectations of `tools/screen-recorder`
  except `idle` and `input`, most of the `cli_compat` test.
- Settings: `chat.answerMenus`, `chat.engine`. DESIGN's "Chat over the terminal" chapter is
  replaced.

**Stays:**

- The Terminal layout as a plain terminal: `B/term.rs`, ConPTY, `B/termapp.rs`, `B/termfind.rs`,
  `B/termkeys.rs`, selection, `TERM`, "Classic terminal view". Shell panes. The sign-in tab.
- One small screen read: "the terminal's input line is idle and empty", with the `/exit` typing
  of `VC/goal.rs:756-860`. It lets a terminal tab sleep and move back to Chat cleanly. Its two
  recordings (`idle`, `input`) stay required for every version Switch takes. The alternative is
  Q4.
- Everything read from files: `C/transcript*`, agents, shells, workflows, tasks, denials, local
  command output, Files and Outputs, recall, context, usage.
- The composer, drafts, chips, cards' drawing, `VC/question/preview.rs`, `C/goal.rs`, handover
  building and its pipe, auto handover's sampling, `B/tab_memory.rs`, the safeguards, attention's
  toasts, the tray.
- `crates/stream`, its fixtures and the stream scripts. `tools/cli-compat.ps1 -KeysOnly`.

## 7. Settings

- One global choice: Settings › Chat, "Chat talks to Claude Code": **Directly (JSON)** or
  **Through the terminal**. Stored as `chat.engine` (`"json"` or `"terminal"`) in `ChatPrefs`
  (`C/config/chat.rs`). The key is written only when the user chose; a missing key means the
  build's default.
- Default: `"terminal"` while JSON is being built (Stages 2 to 5). It becomes `"json"` in the
  release where Stage 6 passes. Users who never chose move with the default. Users who chose keep
  their choice.
- Per tab there is no setting. A tab remembers the engine it runs in (`engine` in
  `terminal-tabs.json`, next to `draft`) and reopens in it. A saved tab without the field uses
  the global choice; one saved in the Terminal layout stays a terminal. Older builds must ignore
  the new field (check `B/resume_tabs_disk.rs`).
- Changing the setting never restarts a running process. It applies to new tabs and to a tab's
  next start or wake.
- **One session in JSON mode, once (owner, 2026-12-03).** Shift+double-click on a Sessions row,
  or the row menu with Shift held ("Open in JSON mode" or "Open in JSON mode as…"), opens that session as a JSON tab in the
  Chat layout whatever the setting and the default layout say. Only for that opening: the tab is
  saved without `engine`, and a restart with tabs, a wake after sleep or a relaunch follows the
  setting ("no remember, always what the setting is set to"). The New session dialog's "Open in
  JSON mode" tick box (shown only with the setting on the terminal, off at every opening, CLI
  only) does the same for a new session. See "Decided while building".
- With "Directly (JSON)": the Terminal layout of a tab is the per-tab way to the terminal
  (section 2). "Answer menus from the chat" is hidden. "Classic terminal view" applies to
  terminal tabs only.
- Automatic fallback: a Claude Code version without a JSON pass, a failed `initialize`, or a
  marks file that cannot be written starts the tab through the terminal and says so once.
- No migration of data: transcripts, accounts, marks, drafts and saved tabs are the same.

## 8. Stages

Each stage can be merged alone, behind the setting. Stages 0 and 1 change nothing the user sees.
Stages 2 and 3 are released together: without the move a stream tab has no way to the terminal.

**Stage 0: record (the first to build).** No app change.

- Build `crates/stream/src/wire.rs` and the recorder's `stream` subcommand. The recorder starts
  Claude Code through Switch's own launch code (the account's environment, every session variable
  removed), never from inside another Claude Code session.
- Record again every fact marked "seen", this way. Then record, in this order, because the design
  depends on them in this order:
  1. A stream-written session resumed in the terminal by `--resume <id>`, and back.
  2. Whether `sessions/<pid>.json` is written, and with what.
  3. Identity: `/clear`, and a plan approved with "clear context": the reset frame, the next
     `init`, the new transcript's `derived-from`. The first `init` of a resumed session.
  4. Sends: a uuid on a message; `user_message_uuid(s)` on frames and results;
     `command_lifecycle`; a send during a `Bash sleep 20`; two sends close together;
     `cancel_async_message`; Send now; a send while something is asked.
  5. Stop: naming the turn; with a background agent and a background shell running, with and
     without `spare_background_tasks`; with `cancel_queued`; while something is asked. Each
     against the terminal's Esc.
  6. Requests: `ExitPlanMode`; a question with several choices and with free text; deny with
     `interrupt` true and false and with an empty message, against the terminal's "No"; a request
     from a subagent; two requests at once; `control_cancel_request`; an MCP elicitation,
     declined.
  7. Transcript records Chat reads, from a stream run: queued messages, `toolDenialKind`,
     thinking, `continued-in`, compaction, local command output, agents' side files, tasks.
  8. Hooks from `--settings` (rollover, Stop, SessionEnd on closing stdin) and
     `DISABLE_AUTO_COMPACT`.
  9. As text: the handover skill, a user skill, `/effort`, `/rename`, `/ultracode`, the
     `ultracode` keyword, `!`, `@file`; and the terminal-only commands (`/rewind`, `/login`,
     `/resume`, `/theme`, `/vim`, `/doctor`).
  10. A turn that starts by itself; `stop_task`; the `background_tasks` request.
  11. Pictures as content blocks, and their size limits.
  12. Ending: closing stdin at rest, during a long turn, and with a background shell; ending
      Switch's own process. Each time: exit code, time, which processes are left. The same for
      the terminal's end today.
  13. Start: time to the `initialize` reply and to the first `init`; MCP servers `pending` in
      the first turn, in both engines; the memory of an idle stream process and its tree.
  14. Trust: an untrusted folder with project settings, hooks and an MCP server; a folder inside
      a trusted repository; the key in `.claude.json`.
  15. Prompt cache after a move.
  16. Flags: each kept flag with `-p`; `--permission-prompts host` without the hidden flag.
- Result: a go or no-go list in this file, one line per item, and `used.txt`.
- Cost: under a dollar with Haiku (the probe's 15 runs cost a few cents).

**Stage 1: the crate.** `Session`, `Child`, `caps`, the log, `Fake`, `fake-claude`.

- Tests: every fixture replayed through `Session` with the expected state after each line; a
  line of every known type with each optional field missing; unknown types and fields; lines out
  of order (`control_response` before the partial answer, as the interrupt does); a batch of
  sends closed by one `result`; a send no result ever names; a reset in each trigger; an ask left
  by a `result` and by a Stop; an elicitation declined; a 64 MiB line; a child that dies
  mid-line; `fake-claude` over real pipes for the ends of section 2 (a windowless child is gone
  after a hang, a child with a window is not).

**Stage 2: a stream tab, opt-in.** In this order:

- `Tab::program()` at all 38 sites, with the grep test. No behaviour change.
- `Place::Stream`, `launch::stream`, start and end, the trust check.
- Identity from the id, resets followed, the owner record and the parent link, the mark that
  keeps the session in the list, saved tabs with `engine`, restored tabs asleep until shown.
- Send, turn state by uuid, Stop (named, sparing background work) with `stop_task`, permission
  and question cards, requests Chat cannot answer, attention, the protocol log.
- No `DISABLE_AUTO_COMPACT` on a stream tab. A feature not built yet says "Needs the terminal".
  The setting exists and is off.
- Tests: Chat's tests with a `Fake` link (send while starting, a request then Allow, Deny, two
  requests, a cancelled request with a late click, Stop then `result`, a `Malformed` request,
  `/clear` then a send to the new session, process death in each phase); the typing measurement
  of section 3; the list shows a stream-written session; a session open in a stream tab cannot
  be opened or deleted elsewhere; a hidden stream tab raises attention.
- By hand: one real session with a tool call, a question, a `/clear` and a Stop.

**Stage 3: move, sleep, wake.** The layout decides the engine; the rest checks; carried model,
effort, mode; sleep and wake of stream tabs.

- Tests: with `fake-claude` and the terminal stand-in process: a move refused for each hold, a
  move at rest in both directions, a move within 20 s of the launch in both directions, never
  two processes for one session (the new one starts only after the old one is gone), a failed
  start leaves the tab asleep with its draft, restore after a restart of Switch.

**Stage 4: parity for daily use.** Queue bubbles, cancel, Send now if it exists; "Run in
background"; the command picker from `init`; model, effort and mode chips; rename; compact;
pictures; goals; Ultracode; the working line.

**Stage 5: handover and background.** Handover into a new tab and in place, auto handover with
`DISABLE_AUTO_COMPACT` for stream tabs, rollover hooks.

- Tests: the in-place handover against a fixture (`/clear`, reset, the next `init`, first
  message, the one Read answered once and a second Read shown to the user); auto handover held
  while a background shell runs.

**Stage 6: the check and the default.** The two name checks and the stream scripts run in
`.github/workflows/cli-compat.yml`; `claude-code-ok.txt` names what passed per version; the
default becomes JSON.

**Stage 7: retire the fallback** (section 6), a release later at the earliest.

For the next release: Stages 0 to 3 make JSON Chat usable as an option. Whether the default
flips in the same release depends on Stages 4 to 6 (Q2).

## Stage 0: what was recorded (Claude Code 2.1.333, through Switch's own launch)

Recorded on 2026-12-02 with `recorder stream` (`tools/screen-recorder/stream/*.txt`), Haiku, in
scratch folders under `%TEMP%`, as the first account. The child's environment is the app's own:
`core::launch::child_removals` removes every `CLAUDE_*`, `ANTHROPIC_*` and `CLAUDECODE` variable;
no `TERM`. About 35 runs, under a dollar. The redacted lines are the fixtures in
`crates/stream/fixtures/2.1.333` (`redact.py`); the app's parser reads all of them with no unknown
or malformed line (`wire::tests::every_recorded_line_reads`). Every fact below is **seen (2.1.333)**
unless it says otherwise. The design's earlier "seen" facts were all seen again.

**The two answers asked for first:**

- **Messages from other sessions: yes, a stream session receives them.** It writes
  `sessions/<pid>.json` with a `messagingSocketPath`, is listed by `ListAgents` as a peer
  (`interactive`, `idle`), and a `SendMessage` to it started a turn by itself: a
  `command_lifecycle` `started` whose `command_uuid` is none of the host's, a `system/init` with no
  `user_message_uuids`, the model's reply, a `result` without `user_message_uuids`, and
  `completed`. The message's text is not echoed on stdout (it is in the transcript). Chat treats
  this as a turn it did not start (`Event::TurnByItself`): Stop, "at rest" and attention work on it
  as on any turn.
- **The terminal's "No" sends this text, exactly:** `The user doesn't want to proceed with this
  tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to
  the file). STOP what you are doing and wait for the user to tell you how to proceed.` Recorded
  from the terminal (`scripts/permission.txt` with `tscopy`): the tool result has that text,
  `toolDenialKind:"user-rejected"`, `toolDenialBeforeRun:true`, `toolUseResult:"User rejected tool
  use"`, then a user row `[Request interrupted by user for tool use]`, and the turn stops. Esc on a
  Write prompt writes the same. A stream Deny with `message` = that text and `interrupt:true`
  writes **the same records**, ends the turn with `error_during_execution` / `aborted_tools` and
  `command_lifecycle` `cancelled`. So a plain Deny is `wire::TERMINAL_NO` with `interrupt:true`
  (Q11). A Deny with a reason and no `interrupt` writes the reason as the result,
  `toolDenialKind:"permission-rule"`, `permission_decision {decision:"reject",
  source:"user_reject"}`, and the turn goes on.

**Go or no-go, one line per Stage 0 item:**

1. **Move: go.** A stream-written session resumed in the terminal (`--resume`, screen recorder)
   showed its earlier turns and answered; resumed back in a stream process, its first `init`
   named the same id and the model recalled both earlier replies. Each transcript row keeps its
   own `entrypoint` (`sdk-cli`, `cli`).
2. **Live record: written.** `sessions/<pid>.json` with `sessionId`, `cwd`, `kind:"interactive"`,
   `entrypoint:"sdk-cli"`, `status` (`idle`, `busy`), `messagingSocketPath`, and a
   `<pid>.<hash>.key` beside it; after `/clear` it names the new session. So `running::find` and
   other windows see a stream tab as they see a terminal tab: **Switch's own holder record is not
   needed** (decided below).
3. **Identity: as designed.** `/clear`: `conversation_reset` (`trigger:"clear"`,
   `new_conversation_id` not the session id, `user_message_uuid` = the `/clear` message), then a
   `background_tasks_changed` still naming the old id, then `system/init` with the new id 0.1 s
   later, then a `result` (`num_turns` 0) naming the new id and the `/clear` uuid. The new
   transcript starts with `mode`, `session-owner` and `derived-from {sessions:[{id:<old>,
   via:"clear"}]}`. **Plan approval with "clear context" does not exist for a stream host:**
   `ExitPlanMode` arrives as `can_use_tool` with `requires_user_interaction:true` and no
   suggestions; Allow leaves plan mode (`system/status` `permissionMode:"default"`) with no reset.
   Plan mode ran on Sonnet (the plan-mode model), back on Haiku after approval. A resumed session's
   first `init` (after the first message) names the resumed id.
4. **Sends: go.** The host's uuid is honoured. `command_lifecycle` (`queued`, `started`,
   `completed` or `cancelled`) names it in `command_uuid`; `init`, `assistant` and `result` carry
   `user_message_uuid(s)`. Two messages sent during a foreground `sleep 20` were `queued`, both
   `started` when the tool ended, and **one `result` named all three uuids**.
   `cancel_async_message`: `cancelled`, reply `{cancelled:true, message_uuid}`. Send now
   (`interrupt` with `send_now` and `message_uuid`): reply `{still_queued:[uuid],
   send_now:"stopped"}`; it **aborted the running tool** (its result is the rejection text) and
   ended that turn `aborted_tools`, then the waiting message ran as its own turn. A message sent
   while a permission request waits is queued and runs after the answer.
5. **Stop: go.** `interrupt` naming the turn with `spare_background_tasks`: reply
   `{still_queued:[], turn:"stopped"}` before the `result` (`error_during_execution`,
   `aborted_streaming` or `aborted_tools`), `cancelled` for its message. A background shell went
   on after it; `stop_task` ended it (`task_updated` `killed`, `task_notification` `stopped`, reply
   `{}`). With `cancel_queued`: reply `{still_queued:[], cancelled:[<queued uuid>]}`. While asking:
   the CLI sent `control_cancel_request` for the request, then the reply and the `result`. A plain
   `interrupt` from a client that declared nothing also left a background shell running.
   **Not recorded:** each against the terminal's Esc; a background agent through a whole Stop
   (Claude Code refused the agent's standalone `sleep 45` and it ended early).
6. **Requests: go.** Questions: one choice, several (`"Apple, Plum"`) and free text all answered by
   Allow with `updatedInput` = the input plus `answers` keyed by the question's text. Two requests
   at once from two foreground subagents, each with `agent_id` (= the agent's task id); denying
   them with `interrupt` stopped both agents (`killed`). Deny: above. **Not recorded:** a Deny
   with an empty message (the model did not ask again), an MCP elicitation (no server that asks).
7. **Transcript records: as today** for what was seen: `queue-operation` rows, the denial records,
   thinking, local command output (`<local-command-stdout>`), task frames. Stream transcripts also
   hold `api-request*` rows (large). **Not recorded:** compaction, `continued-in`, agents' side
   files.
8. **Hooks: go.** From `--settings`: `SessionStart`, `UserPromptSubmit`, `Stop`, and `SessionEnd`
   on closing stdin all ran; `--include-hook-events` adds `system/hook_started` and
   `hook_response`. **Not recorded:** `DISABLE_AUTO_COMPACT`.
9. **As text:** `/effort low` answers "Set effort level to low (this session only)…" (a `result`
   with `num_turns` 0); `/rename x` gives `system/session_title_changed` and "Session renamed to:
   x"; a project skill runs; `!echo` runs the shell and the model then answers about the output;
   `@notes.txt` is expanded; `/context` returns the usage table as the result; `/rewind`,
   `/resume`, `/theme`, `/vim` answer "/<name> isn't available in this environment." (0 turns);
   `/doctor`, listed in `terminal_slash_commands`, ran as a model prompt that asked for a Bash
   call. **The `ultracode` keyword did nothing visible**: no attachment, nothing before the model
   call. **Not tried:** `/login` (it signs in), the handover skill (it would run a handover),
   `/ultracode` and `/compact` (queued behind an unanswered request).
10. **Turns by themselves: seen** when a background shell ended (an `init` with
    `user_message_uuids:null`, a `result` without them) and for another session's message.
    `stop_task`: above. `background_tasks` answered `{}` (nothing was in the foreground).
11. **Pictures: go.** An image block (a 32×32 PNG, base64) with text in one message: answered
    "Red". **Not recorded:** size limits.
12. **Ending:** stdin closed at rest: gone in 0.4 to 1.0 s, exit 0 (exit 1 after an aborted turn).
    During a foreground Bash: gone in 0.6 s. **With a background shell, having declared
    `perTaskStopAffordance`: still running 20 s later**; killing `claude.exe` then left the shell's
    `bash.exe` running. Without the declaration it left in 1 s and the shell ended. **With a
    permission request unanswered: still running 10 s after stdin closed.** Switch killed (the
    recorder ended from outside): Claude Code left 0.9 s after its pipes closed. **Not
    recorded:** the terminal's end, for comparison.
13. **Start:** `initialize` answered in 0.33 to 0.6 s (up to 6 s while other builds ran); the
    first `init` came 0.1 to 1 s after the first message; one MCP server of nine was still
    `pending` in it. Idle: `claude.exe` 232 MB working set (534 MB private); with its children
    (`conhost`, `node`, `powershell`, `sprawl`) about 410 MB.
14. **Trust:** in a folder never trusted, `-p` ran the project's `UserPromptSubmit` hook from
    `.claude/settings.json`, started its `.mcp.json` server, and wrote no `hasTrustDialogAccepted`.
    So Switch's own question (Q3) is required. Keys in `.claude.json` are absolute paths with `/`.
    **Not recorded:** the key for a folder inside a repository.
15. **Prompt cache after a move:** first terminal turn after a stream one: 21,971 tokens read from
    the cache, 26,179 written; first stream turn after the terminal: 31,556 read, 18,508 written.
    Part of the prefix differs between the engines: each move re-writes roughly 20k tokens.
16. **Flags:** without `--permission-prompt-tool stdio`, with `--permission-prompts host`, the
    request still came: the hidden flag is not needed on 2.1.333 (kept). `--append-system-prompt`,
    `--effort`, `--add-dir`, `--allowedTools`, `--permission-mode acceptEdits` and `--agent` were
    taken together under `-p` (`init` showed `acceptEdits`; `additional_directories` stayed empty
    in `init` even with `--add-dir`).

**What this changes in the design:**

- Section 2, "Running marks": no holder record of Switch's own; the CLI's live record does it.
- Section 5, "Plan approval": Approve, and "Keep planning" with text; no "clear context".
- Section 5, "Ultracode": the switch is shown unavailable in a stream tab, with its reason.
- Section 5, "Send now": it aborts the running tool call. Kept behind `interrupt_send_now_v1`.
- Section 2, "Ending": before closing stdin, answer or cancel what is asked (Stop first); a clean
  end waits while background shells run, so the hang rule (end what has no window) is what ends
  them, as the terminal's close ends what shares its console.

## Stage 2 as built

Behind Settings › Chat › "Chat talks to Claude Code" (`chat.engine`, written only when chosen;
"Through the terminal" by default). With it on "Directly (JSON)", a Claude session opened in
a tab (new or resumed) in the Chat layout starts as a stream tab; everything else opens as
before.

Built:

- `Place::Stream` and `launch::stream` (core): the session's launch with the stream flags first,
  Switch's own `--session-id` for a new session, the default permission mode left out, a trailing
  `-- <prompt>` taken off (written as the first message after `initialize`).
- The trust check (`accounts::folder_trusted`, read only), and Switch's own question for a folder
  Claude Code does not trust ("Start Claude Code in this folder?"; Start, Cancel). The answer is
  kept in Switch's settings (`chat.trustedFolders`) and covers the folders below. Until it is
  answered the tab exists but its process does not; Cancel leaves it so, and Send asks again with
  the text kept in the box.
- Restored stream tabs start when first shown (Q8): the restore opens them with no process, and
  the shown one starts at the next tick.
- The mark that keeps a stream-born session in the list (`openedInTab` in the marks, set at launch
  and after a reset): `Session.worker` is cleared where the scan is joined with the marks. While
  the marks file cannot be written, tabs open through the terminal.
- After a reset: the new transcript's `derived-from` must name the old session; then the parent
  link and the list mark are written. A transcript that names another session, or has lines but no
  such record 10 s after the reset, stops sending (`Reason::Identity`). The owner record
  (`record_verified_owner`) is written once the stream's `init` names the tab's session.
- Saved tabs keep the engine they ran in (`engine` in `terminal-tabs.json`; older builds ignore
  it). A JSON tab is saved with `"engine":"json"`; other rows are written as before, without the
  key, so the file of a window with JSON mode off does not change. A row saved as `terminal` (not
  written by this build, read for a later one) reopens in the terminal; a row without it follows
  the setting and its saved layout.
- `stream_tab`: the tab's `StreamTab` (link, `Session`, protocol log), opening, draining, the end.
- Chat (`view/chat/stream.rs`): Send (text and attached paths, written at once, also during a
  turn), Stop (named turn, background spared, queue back into the box), slash commands as text
  with the terminal-only ones refused, the gate from the session, notices for the events,
  attention on a request or a turn's end (hidden tabs too), resets followed to the new session,
  the process's end.
- Cards (`view/chat/question/stream_card.rs`): the existing permission card filled from the
  request (each understood suggestion its own choice, with its scope), answered by request id;
  "No, and tell Claude…" sends the typed reason; Esc and plain No send the terminal's "No"; a
  question with one choice or a typed answer; a form (several questions, several choices) with
  the card's own pages, sent at Submit as one answer per question (several choices as their labels
  joined by ", "). A subagent's request and one Chat could not read are drawn as the prompt card,
  built from the request (who asks, the tool, the command or file, the reason); an unreadable one
  offers only No. A click on a card painted before another request took its place sends nothing.
- "Copy protocol log" in a stream tab's menu (types, ids and sizes; never content).

Tested: Chat over a `Fake` link (`view/chat/stream/tests.rs`: a send while starting, sends during a
turn, Stop, a request answered and a late click, the terminal's No, a refused command, the
process's end, an unrecorded version, a reset, a tick with no news, the setting off, the trust
question with No, Send asking again and Start, a restored tab starting when shown and not while
hidden); the cards (`stream_card.rs`: a form with several choices and questions, an unanswered
form question, a subagent's request, an unreadable request and a stale click); the saved engine
(`resume_tabs.rs`); `derived-from` reading (`stream_tab.rs`); the child and the session against
the real Claude Code 2.1.333 (`crates/stream/tests/real.rs`, ignored, run by hand: one turn, a
clean end in 0.76 s). **Never tried in the running app.**

The typing measurement under a flood (section 3): done later, see "Typing under a stream flood
(measured)".

## Stage 3 as built

- **The layout decides the engine.** With the setting on JSON, switching a JSON tab to the
  Terminal layout moves its session to the terminal, and switching a terminal Claude tab to Chat
  moves it to JSON mode. A move is a sleep and a wake (`tab_memory`, `Asleep::moving`): the old
  process ends cleanly (stdin closed; `/exit` typed at the idle input for a terminal), and once it
  is gone the tab wakes at once in the engine its layout asks for (`relaunch_tab` asks
  `try_relaunch_stream_tab` first). Never two processes for one session.
- **What must be at rest** is what sleeping already checks (`sleep_hold`, `unrest_for_memory`
  strict), with a JSON tab's rest taken from its session: no turn, nothing asked, nothing queued,
  no goal that may send, no handover being written, no subagent, background shell, MCP task,
  loop or monitor, the session verified. A JSON tab that is not at rest keeps the Chat layout
  and its composer says why ("Not moved to the terminal: a background shell runs."). A terminal
  tab that is not at rest gets the Chat layout over the terminal as before, and the same kind of
  line says it stays on the terminal.
- **The 20-second guard** (`launch::resume`) is skipped for a move only
  (`launch::resume_moved`, `Source::resume_moved`): Switch ended the process itself and saw it
  gone. The running check under the launch reservation stays.
- **Carried:** the permission mode (`acceptEdits`, `plan`, `auto`) from a JSON tab, as
  `--permission-mode` on the resume. Not carried: model and effort (a session that set them refuses
  to move or sleep, as a terminal tab does today: "a model, effort or folder was set in this
  session"); "allow for this session" answers; background work (the move waits for it).
- **Sleep and wake of JSON tabs:** a hidden JSON tab idle for the sleep time sleeps as a terminal
  tab does: stdin closed, what is left after 8 s ended (the hang rule), the tab holding no process.
  It wakes when shown, as a JSON tab again (a Chat-layout tab with the setting on), with its draft,
  layout and permission mode. The memory trim takes the stream process's pid as for a terminal.
- **A JSON tab whose process never started** (a restored tab, a folder waiting for the trust
  answer) moves to the terminal at once: nothing to end.

Tested (`view/chat/stream/tests.rs`): a hidden JSON tab at rest sleeps by closing stdin, keeps its
permission mode for the wake, does not say "Claude Code ended", and holds no process once gone; a
JSON tab keeps Chat while a turn runs and says why; the Terminal layout moves a resting JSON tab
(stdin closed first, the tab marked as moving, the next look soon, the stream gone before any
wake); a tab that never started moves without ending anything. **Not tested:** the wake itself into
each engine (it spawns a process: Claude Code, or the demo's stand-in), the 20-second guard skip
against a real launch history, a terminal tab's move to JSON (its `/exit` path is today's sleep
path, tested there). **Never tried in the running app.**

Not built yet: what Stages 4 to 7 list.

## Stage 4 as built (in part)

- **Pictures:** a pasted picture goes as a PNG image block after the message's text, in the same
  message (Stage 0: answered). A picture over 3.75 MiB as PNG is refused with a notice (its base64
  stays within the API's 5 MB per image; Claude Code's own limit on an image block is not
  recorded). A picture still being read, or one that failed, holds the send. The text of a
  message with pictures is what a Stop puts back; the pictures are not put back.
- **Permission mode chip:** a click asks for the next mode of Claude Code's own cycle (default,
  accept edits, plan, auto, default; bypass and don't ask go to default) by `set_permission_mode`;
  the chip shows the mode the stream reports (`system/status`, `init`). Nothing is typed. A refused
  change leaves the chip as it was and says so in the composer's notice ("Claude Code refused the
  permission mode change.", or "Claude Code refused Auto mode."); the next click clears that notice
  before it asks. Auto is skipped for the session when the settings turn it off: the newest
  `get_settings` reply says `permissions.disableAutoMode`, or a refusal came with `error_code:
  auto_mode_settings` (fixture `auto-mode-disabled`; the notice then says the chip will skip Auto).
  A refusal for another reason (the model) leaves Auto in the cycle. A new session (`/clear`)
  forgets a refusal.
- **Model and effort chips:** a choice is sent as `/model <name>` or `/effort <level>` text (both
  seen to work as text). Print mode applies `/effort <level>` for the session only ("Set effort
  level to low (this session only)", fixture `commands`), where the terminal saves it as the
  account's default; the chip shows the level `get_settings` says is applied (`applied.effort`).
  `apply_flag_settings` with `effortLevel` sets it too, without a transcript record, but turns
  Ultracode off unless `"ultracode": true` goes with it (recorded 2026-12-02); not used. "Open the CLI's own /model menu…" and Ultracode are greyed out in a JSON
  tab ("not in JSON mode"): there is no CLI menu. Ultracode is offered (below, "Ultracode").
- **Rename:** Switch sends `rename_session`. The stream's `session_title_changed` updates the tab
  title and can also come from a user rename or automatic naming. After an in-place handover,
  only a timely, successful `control_response` with the handover request's ID in the destination
  session adds the requested name to the divider. Switch saves the name and request ID in
  `completedHandover.rename` in `marks.json`. A refusal or missing reply leaves the divider unnamed.
- **The command picker** lists, once the first `init` came, only the commands the running version
  offers (`init.slash_commands`), less the ones it keeps for the terminal; a name the built-in
  table does not know is listed with no description. Before the first `init` the table is shown,
  and the refusal of terminal-only commands still applies when one is sent.
- **Goals:** a goal's reminder goes as one message when the JSON session is at rest (`rests` takes
  the session's rest), counted once written; there is no input line to wait on.
- **Working line:** "Working…", "Compacting…", "Retrying (n)…" or "Stopping…" with the time since
  the turn began, "Waiting for your answer" while the main conversation asks. Lost: the CLI's own
  word and its token count.
- **Compact and Clear chips:** `/compact` and `/clear` as text, with today's confirm dialogs (as
  built in Stage 2); compacting shows on the working line.

Tested: a picture as an image block after the text; the mode chip's request and the label the
stream's status gives; a tab rename as a request; the picker's list after `init`; the working
line's words and timer; base64; a goal's first message in a JSON tab, set while a turn with an
MCP task runs: one message at the turn's end, never into the turn, never twice
(`view/chat/stream/tests.rs`, 2026-12-02); Stop pausing a goal there. **Never tried in the
running app.**

- **Forks and handovers into a new tab** open as JSON tabs too (with the setting on, in the Chat
  layout): a launch that names its session (`--session-id`, a handover's new session, a fork's
  copy) runs that session, and a handover's first message goes to stdin after `initialize` (its
  `--allowedTools=Read(<file>)` stays a flag). Before this a fork in JSON mode would have followed
  a session id of Switch's own and lost its identity at the first `init`.

- **Queue bubbles, Cancel, Send now:** a message sent while a turn runs is a quiet bubble after
  the conversation, from the session's sent messages by uuid (`Session::queued`: written into a
  running turn, or confirmed `queued`, and not `started`), until its turn takes it. Each bubble has
  its own **Cancel** (`cancel_async_message` by uuid; once Claude Code says `cancelled:true` its
  text goes back into the box before the draft, as Stop puts queued text back) and, where the
  version lists `interrupt_send_now_v1`, its own **Send now** (`interrupt` with `send_now` and that
  uuid; Stage 0: Claude Code ends the running step and runs that message next; the others stay
  queued). While either is on its way the bubble says "Waiting for Claude Code…" and offers
  nothing. A click names the bubble the frame drew; one whose turn already took it sends nothing.

Tested (`session/tests.rs`, `view/chat/stream/tests.rs`): bubbles until the turn takes each; a
cancel whose `cancelled` frame comes before its reply (the recorded order) still puts the text
back; a cancel that came too late puts nothing back and may be asked again; Send now only where the
version lists it, naming one message; a click on a bubble that moved names nothing.

- **Run in background and Stop on one task:** the background controls' card (the same one a
  terminal tab shows) is filled from the session and the transcript instead of the screen. "Run in
  background" is offered for the running shell call when it is the turn's only pending call and
  nothing is asked, and sends `background_tasks` with that call's tool use id (Claude Code's Ctrl+B
  by request), once until the call moves. Each background shell running and each background agent
  launched and not ended has its own **Stop**, which sends `stop_task` with its task id (the
  shell's id, the agent's id; Stage 0: `task_updated` `killed`, reply `{}`) and reads "Stopping…"
  until the transcript shows it ended. A refused or unanswered request offers the control again
  and says so on the card. Stop in the composer still ends only the turn (owner, Q10).

Tested (`stream_card.rs`): Run in background names the call once and is gone when the call moved;
each shell and agent has its own stop by task id, asked once, offered again after a refusal;
nothing goes to the background while a request waits.

Not built yet in Stage 4: nothing.

## Stage 5 as built (handover in place, automatic handover)

- **Handover in place in a JSON tab** (`view/chat/in_place/stream.rs`): `in_place_target` takes a
  JSON tab whose process has started. Its steps are those of the terminal path with nothing typed:
  `/clear` is written as a message only when the session is at rest (no turn, nothing asked or
  queued) and the box holds no draft. Background jobs continue in the same child. The reset the stream
  reports is followed to the new session (`stream::drain`, the `derived-from` check as for a typed
  `/clear`), and once the new transcript is read the handover goes once as its first message. The
  automatic summary's checks are the same (`pending_auto`, `auto_basis`, the saved file). Deadlines,
  the one retry of a step and the reasons are the terminal path's, with a separate reason when
  the stream has yet to come to rest.
- **No focus taken:** a JSON tab's handover runs in the tab where it is, shown or not; it is never
  brought to the front (`ready_in_place_tab` does nothing for it), and nothing holds it for the window
  being minimized or the tab being behind. Since 2026-12-03 a terminal tab's handover is not brought
  to the front either; unlike this one it still needs that tab's Chat view and a window that takes
  writes (DESIGN.md, "Continuing in place").
- **The one Read of the handover file** is answered by its request's id: a `can_use_tool` for
  `Read` of exactly the saved file (any spelling of the same absolute path), from the main
  conversation, in the handover's new session, is allowed once (what a new tab gets as
  `--allowedTools=Read(<file>)`). Any other request, and a second Read, is the user's card. The
  first turn's end drops it.
- **Automatic handover watches JSON tabs** as terminal ones: with the setting on, a JSON tab starts
  with `DISABLE_AUTO_COMPACT=1` and, in the agent mode, the rollover hooks (Stage 0: hooks from
  `--settings` run under `-p`), and `tab.auto` is managed and attached at the launch's transcript
  length. The watcher uses the same soft and hard points and focus rules as for a terminal tab.
  A handover into a new process waits for background work.

Tested (`view/chat/stream/tests.rs`): a handover in place that waits for a turn to end, then
`/clear`, the reset followed, the first message once, done, in a tab not shown. A running
background shell allows `/clear`. The one Read is allowed once by id, another file and a second Read shown.
**Not tested:** the automatic handover's start in a JSON tab (the watcher's tests drive terminal
tabs; the launch env needs a real account); `DISABLE_AUTO_COMPACT` itself under `-p` (Stage 0 did
not record it). **Never tried in the running app.**

## Stage 6 as built (the check; not the default)

- `crates/stream/used.txt`: the 71 names Chat depends on, 63 public (in `sdk.d.ts`) and 8
  internal (`command_uuid`, `send_now`, `spare_background_tasks`, `session_title_changed`,
  `unsupported_request` and the three capability names); 89 with the rewind's (70 public, 19
  internal; "Rewind as built"), 93 with the suggestions' (72 public, 21 internal). Checked by hand against `claude.exe`
  2.1.333 and `@anthropic-ai/claude-agent-sdk` 0.3.333, whose `claudeCodeVersion` is 2.1.333 (so is
  0.3.334's; the check takes the last).
- `claude_switch_stream::compat`: `check_names`, and `replay` with `check`, a recording read by
  `Session` and held to its script's expectations (`expected`: the `initialize` reply, a turn ended
  without error, requests asked, a reset to another id, at rest at the end, and for `stop` every
  message its reply cancelled put back; never an unreadable line, a line type the parser does not
  know, or a lost identity). The recorder's requests are noted as the session's own under their
  ids, so their replies are read as the app reads them (a Stop's, a cancel's, a Send now's). Every recorded fixture passes (`every_recorded_script_passes_its_
  expectations`), and a recording that lost its request or its lines fails.
  Since the review of 2026-12-03 the expectations fail when the feature failed, not only when a
  request was missing: `permission-allow` and `plan` need every call the host allowed to have run
  without an error (`Allowed`); `permission-deny` and `plan` need every denial's result to be an
  error carrying its words, a plain No to have stopped its turn and one with a reason to have let
  the model go on (`Denied`); `question` needs each call's result to name every answer
  (`Answered`); `picture` needs a turn's result to say "red", the picture's colour, as a word of
  its own and with nothing saying the picture could not be seen in its sentence or one before it
  (`Says`; "shared" passed at first, and review 2 found "Red. I don't see anything else." failed);
  `agent-asks` needs each subagent's answer honoured: an allowed call ran, a denied one's result
  carries the denial, and a plain No stopped that subagent (no more of its lines before its Task
  call's result) while one with a reason let it go on (`AgentsHonoured`; review 2: only the
  number of requests was checked). Each
  is read from the recording by the call's `tool_use_id` (`compat::answers`), and a fixture
  changed to show the feature failing fails (`a_recording_where_the_feature_failed_fails_its_
  expectations`).
- **The recorder writes what the app writes** (review, 2026-12-03). Messages, pictures, Allow and
  Deny, and every request the app sends with those fields go through `wire::encode`; a picture is
  the text, then the image block, as Chat sends it (the recorder sent the image first). A request
  the app never sends (`get_context_usage`, `bogus_request`) and the `raw`, `error` and `sayx`
  forms stay the script's own, and the recorder notes such a request. A request the app sends,
  written by the script with other fields, ends the run (review 2, 2026-12-03: it was written as
  the script had it with only a note, so a recording passed for a line the app does not send);
  one sent so on purpose is a `requestx` (`initialize {}` in `stop-plain` and the two
  `auto-mode` scripts, an `interrupt` with `spare_background_tasks: false` in `ultracode`), noted
  as such. A test reads every script and fails on such a request before any run. **Re-recorded** (2026-12-04)
  by this recorder: `plain`, `sends`, `permission-allow`, `permission-deny`, `question`,
  `picture` (text, then the image), `clear`, `stop` and `rewind` with 2.1.336 (CI run
  47306198892, `crates/stream/fixtures/2.1.336`) and `plan` with 2.1.335 (`fixtures/2.1.335`);
  each passes its expectations (`the_newer_recordings_by_the_current_recorder_pass_their_
  expectations`). The 2.1.333 fixtures, by the older recorder, stay for the other scripts.
- `recorder names` and `recorder stream-check` (the recorder now depends on the stream crate, as
  the design said).
- `.github/workflows/cli-compat.yml`: after the screen check, the names (no key; the SDK package
  read from the npm registry), then eight stream scripts recorded with the key (`plain`, `sends`,
  `permission-allow`, `permission-deny`, `question`, `clear`, `stop`, `picture`) and checked;
  nine with `rewind` (the files and the conversation must both be rewound).
  A failure goes into the version's issue with the screens'. Since the review (2026-12-02): each
  JSON step keeps its result in its output and ends green, so a finding in the names no longer
  skips the recordings and the issue; the marker records every check together (`ok` only when the
  screens, the names and the recordings all passed, owner Q1); a JSON check that could not run
  whole (the names unreadable, a script that did not finish, no recording) fails the job, so no
  marker is written and the version is checked again, and it goes into the issue too.

Tested: the module's tests; `recorder names` against the installed `claude.exe` 2.1.333 and the
SDK's `sdk.d.ts` (all 71 found); `recorder stream-check` over the fixtures (all as expected).
**Not run:** the workflow itself (it runs on GitHub with the key; the YAML parses).

Not built: `claude-code-ok.txt` (the list of versions that passed, which the start-up version
check in TODO is to read; that check is not built either), and the default: JSON stays off by
default (owner, Q2).

## Rewind as built (Q6)

Recorded first with 2.1.333 (`tools/screen-recorder/stream/rewind.txt`, fixture `rewind`, Haiku,
two runs): three Write turns, then `rewind_files` as a dry run (`{canRewind:true,
filesChanged:[both files], insertions:1, deletions:2}`), `rewind_files` (`{canRewind:true,
skippedLinks:0}`: the overwritten file back to its first text, the file created after the prompt
deleted), and `rewind_conversation` (internal, not in `sdk.d.ts`; its schema read in `claude.exe`).
Without `last_seen_user_message_uuid` it refused (`{rewound:false, reason:"stale_target"}`); with it
(the newest prompt) it answered `{rewound:true, targetMessageUuid, prefillText:<the prompt's text>,
precedingAssistantUuid, removedUserMessageUuids, ...}` in 2 ms and appended one transcript record,
`{"type":"last-prompt", "leafUuid":<the kept answer>, "rewound":true, "cutUuid":<the prompt>}`. The
next message's `parentUuid` was the kept answer, and after a resume the model knew only the kept
turns and the one after the rewind: the rewind is on disk, not only in the process.

Built:

- **"Rewind to here…"** (and Rewind under a prompt) in a JSON tab goes by request, no keys. Only at
  rest: no turn, nothing asked, sent or queued, no handover or goal on its way, and no background
  work (a subagent, a background shell, a task that has not reported); each refusal says which.
- **The preview first:** `rewind_files` with `dry_run` for the prompt's uuid (read from its
  transcript line: only the record's `type` and `uuid` are taken, without building the record,
  which a prompt with pictures makes tens of megabytes, and the chosen prompt's line is read once
  when it is the newest; review, 2026-12-03). The card then offers Claude Code's own choices, worded as its rewind screen:
  "Restore code and conversation", "Restore conversation", "Restore code" (the code ones only when
  the preview names files Claude Code can restore) and "Never mind", with what changes (+/- and the
  files) and Claude Code's warning. Nothing goes without a click.
- **The files, then the conversation:** `rewind_files`, then `rewind_conversation` naming the
  prompt and the newest prompt Chat shows. The tab must still be at rest at the click, and what
  the card was drawn for must still hold (second review, 2026-12-02: the newest prompt was read
  once, at "Rewind to here…", so a prompt that came before the click restored the files and then
  had the conversation refused as `stale_target`): the newest prompt Chat shows must be the one
  the card named (the same item of the same transcript, kept when the card was drawn, so the
  click reads no record on the window's thread; review 2, 2026-12-03), no compaction may have come after the message (Claude Code rewinds
  its conversation only after the last one: `target_not_found`; "Rewind to here…" on such a
  message is refused at once), and a choice that restores files first asks a new dry run, which
  must say what the shown one said (which files, how much, whether it can); else nothing is sent
  and the card says why (a changed preview is shown again to choose from). While a
  rewind request is on its way nothing is sent (`Hold::Rewinding`, "Rewinding…"), and nothing
  automatic starts (`Session::at_rest` is false).
- **Done:** the prompt's text (`prefillText`) goes back into the box before the draft, as the
  terminal's rewind puts it into its input; the conversation drops the later turns at once (the
  transcript reader follows the `last-prompt` rewind record, `C/transcript/active.rs`), and stays
  so after the next prompt and after a resume.
- **Refusals** say Claude Code's reason: busy (`turn_running` and the like), a later message than
  Chat shows (`stale_target`, `unseen_later_turn`), the message gone (`target_not_found`), files that
  could not be restored (nothing else is done then), files restored but the conversation refused
  (said so). No answer within 20 s says so and asks nothing again; a files or conversation
  request without its answer still counts as on its way (second review, 2026-12-02): Claude Code
  may still be restoring or cutting, so nothing is sent and no other rewind starts until its
  late answer or the process's end (`Session::rewinding`; a preview, a dry run, does not hold).
  The notice says so, and that closing the tab frees it if no answer ever comes (review,
  2026-12-02).
- **File checkpointing:** a JSON tab starts with `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`
  (what the Agent SDK's `enableFileCheckpointing` sets): under `-p` Claude Code backs files up
  only with it; the terminal does by default. The recorder sets it too.
- A typed `/rewind` says to rewind from the message. The names are in `used.txt`; CI records
  `rewind` and checks that both rewinds were done (`compat::Expect::Rewound`).

Tested: the requests' lines (`wire`), the session's rest and hold around a rewind and its reply and
timeout (`session`), the recording against its expectations and a refused one failing (`compat`),
the transcript reader hiding the rewound turns at once and after the next prompt (`active`), and in
a JSON tab over a fake Claude Code (`view/chat/stream/tests.rs`): the preview names the prompt's
uuid, the choices, files then conversation with the newest prompt named, the text back before the
draft; refusals while a turn or a background shell runs, a preview with no files (conversation
only), Never mind sending nothing, an unrestorable preview, Claude Code's refusal, no answer.
**Never tried in the running app.** Not recorded: `rewind_files` without the checkpointing
variable (the schema says it needs it), a rewind behind a compaction.

## Suggestions as built (Q7)

Recorded with 2.1.333 (`tools/screen-recorder/stream/suggest.txt`, fixture `suggest`, Haiku, three
short runs in `%TEMP%`; their sessions deleted afterwards):

- The message: `{"type":"prompt_suggestion", "suggestion":"write the script", "uuid":…,
  "session_id":…, "written_at":…}`, 1.1 to 1.3 s after the turn's `result`, at most one per turn.
  It is not written to the transcript.
- Asked for by `--prompt-suggestions` (the SDK's `promptSuggestions`). None came on the first two
  runs: the account's `settings.json` has `promptSuggestionEnabled: false`, and Claude Code's
  `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true` wins over it (its own rule, read in the binary). Even
  then none comes on the first turn, nor after a turn that wrote more than 10,000 tokens to the
  prompt cache (`cache_write`; the second turn wrote 12,246 here): in the four-turn run the third
  and fourth turns each got one.
- Cost: each is one more model call that reads the conversation from the prompt cache (here about
  34k tokens read, about 500 new input tokens and 140 output); with the turn after it, the
  session's running cost rose by $0.0008 on Haiku. Claude Code skips it when the cache is cold.

Built:

- **Settings › Chat, "Suggest the next prompt"**, off by default (`chat.promptSuggestions`, written
  only when on). With it on, a JSON tab starts with `--prompt-suggestions` and
  `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true` (`launch::prompt_suggestions`); with it off nothing
  is passed and nothing changes. Terminal tabs are not touched.
- **Shown, never sent:** a suggestion that comes at rest is the next-prompt chip the terminal path
  already draws under the empty box ("↳ … · Tab"). Tab in the empty box, or a click on the chip,
  puts its text into the box; only Send sends it. It goes once anything runs or is on its way (a
  send, a turn by itself), and one that comes while a message is on its way is dropped.
- **Turning it off** hides the shown suggestion in every JSON tab at once and shows no more;
  turning it on applies from a tab's next start (a process is never restarted for a setting).
  The flag and the variable are decided when a tab's process starts, from the setting then
  (`stream_tab::spawn_now`), not when the tab is made (second review, 2026-12-02: a restored tab
  that waits to be shown, or one waiting on the trust question, was made with them and started
  with them after the setting was turned off).

Tested: the line (`wire`), the session dropping a late one (`session`), the recording against its
expectations (`compat`, `recorder stream-check`), the setting's default, saving and Restore defaults
(`config::chat`, `chat_page`), the flag and variable only on a JSON-mode launch (`launch`), and in
a JSON tab over a fake Claude Code: nothing shown while off, shown when on, Tab fills the box and
sends nothing, gone after a send, a late one not shown. **Never tried in the running app.** Not in
CI: the CLI's own rules (third turn, warm cache) make a short recording uncertain.

## Typing under a stream flood (measured)

How (2026-12-02, as main's typing work measured, `docs/TODO.md` "Typing latency"): release build,
`claude-switch --demo`, window 1600x1000, `tools/keybench.ps1` posting 200 keys at 50 ms and as
many Backspaces (400 keys a run), each case twice, timed by `CLAUDE_SWITCH_KEYTRACE`; "load" is 28
busy processes on the 28 logical cores (i7-14700KF), CPU at 100 %. `--demo` opens no JSON tab by
itself, so a hidden option does it: `--demo-stream ARGS` makes the demo tab a JSON tab over
`fake-claude ARGS` (the test stand-in beside the program, built with the stream crate's `fake`
feature). The streams:

- **quiet**: `echo` (answers `initialize`, then nothing): a JSON tab with no stream work, the
  baseline.
- **flood**: `flood 1000 45 5000000 50 assistant`: 1,000 lines a second for 45 s, one in 50 an
  `assistant` line that wakes the window, the rest `thinking_tokens` (dropped in the reader
  thread, as real ones are), and a 5 MB line (an `assistant` Write call) in the middle of the
  typing.
- **storm**: the same with every line an `assistant` line: 1,000 window wakes asked for a second.

The 5 MB line is an `assistant` call, not a permission request: a request's card is built from
the transcript's pending call, which fake-claude does not write, so a request would only have
held the box ("Answer Claude's request above", seen in a screenshot) without being typed into.

Key to the end of its frame, median / p90 / p99 / max, ms (two runs each):

| Case | Idle | Under load |
| --- | --- | --- |
| quiet | 6.71 / 9.65 / 11.05 / 11.70; 7.24 / 9.61 / 10.91 / 11.75 | 4.88 / 5.22 / 7.58 / 14.01; 4.88 / 5.18 / 5.44 / 5.91 |
| flood | 5.80 / 8.96 / 10.71 / 11.29; 5.69 / 8.94 / 10.85 / 12.04 | 4.82 / 5.19 / 5.44 / 9.60; 4.77 / 5.10 / 5.41 / 10.23 |
| storm | 4.81 / 8.80 / 10.49 / 11.43; 4.60 / 8.87 / 10.33 / 11.19 | 4.79 / 5.15 / 5.41 / 8.10; 4.86 / 5.20 / 5.81 / 13.17 |

- The key's own handler: 0.02 ms median (0.03 under load), at most 0.15 ms, in every case: a key
  does input work only, with or without a stream. The frame is the rest of a key's time.
- Queued (posted to read): 0 ms median and p90 everywhere; the 15-16 ms seen at p99 and max is
  `GetTickCount`'s step, in the quiet runs as much as in the floods.
- The stream's own work on the window thread (`stream` span, `drain_stream_tabs`): below the 2 ms
  the trace notes in all flood runs; once 2.23 ms in a storm run under load, between keys (put off
  while typing, at most every 100 ms). Lines are parsed in the reader thread, the 5 MB one too.
- Idle runs are faster with a busy stream than with a quiet one (the CPU stays clocked up), and
  load runs faster than idle ones, for the same reason: compare a column, not across them.
- For reference, the demo's own tab without `--demo-stream` (Chat over the terminal path) gave
  5.92 / 9.68 / 11.43 / 13.82 and 7.45 / 9.98 / 11.60 / 12.25 idle, 5.12 / 5.58 / 5.84 / 8.01 and
  5.27 / 5.67 / 7.85 / 8.10 under load; its wakes after the keys took 6 to 7 ms each (the
  terminal path's screen reading, which a JSON tab skips), 154 to 338 of them a run, none
  delaying a key.

So keys are not slowed by stream work, and nothing was changed for it. **Not measured:** a real
window with real Claude Code JSON tabs (the stand-in writes no transcript, so the transcript
reader's share of a real stream is not in these numbers; it is the same reader the terminal path
uses).

## Left after this build (2026-12-02)

Nothing of the design's list is left but making JSON the default, which is not to be done yet
(owner); the start-up version check and `claude-code-ok.txt` (TODO) gate that. Never tried in the
running app with real Claude Code: rewind, suggestions, and everything since Stage 2.

## Decided while building

- **The recorder uses the app's launch code** for the environment (`claude-switch-core` as a path
  dependency, `launch::child_removals`), not a copy. It does not call `launch::new_session`, which
  syncs settings into the account folders.
- **Fixtures are redacted** by `tools/screen-recorder/stream/redact.py`: the account's e-mail and
  organisation, the home folder, the person's own skills and agents, MCP server names; long lists
  in the `initialize` reply cut to 12. Nothing a parser reads is changed. Since the review
  (2026-12-02) the MCP servers' names are taken out wherever they stand, not only in the server
  list: in tool names (`mcp__<server>__<tool>`), /context's table and `server_name`s, and the
  `mcp_status` reply, whose servers' commands, arguments, addresses and connector ids are replaced
  too (`probe`, the recordings' own test server, is kept). The fixtures recorded before were
  redacted again by `redact.py --again` on their raw lines; their tool-name aliases are new ones
  (`mcp-8` and up where the list has seven), as the list's original names were gone. A test
  (`no_fixture_names_an_mcp_server_of_the_person_who_recorded_it`) holds every fixture to it.
  Since the second review (2026-12-02) every skill, plugin and marketplace not built into Claude
  Code has an alias as well: the skills synced from claude.ai (`anthropic-skills:synced-skill-N`
  in the lists, `synced-skill-N` in /context's table, `skillFrontmatter` and the synced folder's
  paths; `redact.py` reads the account's `skills\synced` folder too, and takes a synced skill's
  bare name out of any text only when it is not a plain word nor also Claude Code's own),
  plugins whose path is not `builtin` (`plugin-N`, `plugin-N@marketplace-N`, their folder under
  `C:\Users\me\.claude\plugins`, their skills `plugin-N:plugin-skill-N`; Switch's own handover
  plugin too, whose marketplace is named after the owner), and the shell's path (it named the
  package manager). All 27 fixtures were redacted again with `redact.py --again`, line by line
  from their JSON (every line reads back to the same text, so only those values changed); the
  branch's history still has the old ones until it is squashed on merge (owner's coordinator).
  `no_fixture_names_the_person_who_recorded_it` fails on any skill, command, agent or plugin
  that is neither Claude Code 2.1.333's own (a list in the test, each name a string in its
  `claude.exe`) nor an alias, on a plugin source or marketplace that is not `builtin` or an
  alias, on the repository owner's GitHub name, marketplace or real name (read from the
  repository's own `Cargo.toml` and plugin files) or any GitHub user, and on a path of the
  person's (a user folder other than `me`, or a folder of theirs other than the scratch folder
  and Claude Code's own); `the_fixture_check_finds_what_names_a_person` proves the check finds
  each kind.
- **A line type the parser does not know fails `every_recorded_line_reads`** on purpose: the app
  ignores it at run time, but a new recording with a new type is looked at before it is kept.
- **Stop always names its turn, spares background work and cancels the queue** (Q9, Q10); the
  cancelled messages' texts come back as `Event::PutBack`.
- **Messages written while starting are held by `Session`** and go out once the host accepted
  the version the `initialize` reply named (`Session::accept`), not at the reply itself (review,
  2026-12-02: they went out with the reply, so an unrecorded version got them on its way out). A
  refused version gets nothing: their texts go back into the box (`Session::take_held`). A start
  with no answer in 30 s says so and gives the texts back too; a late answer still starts the
  tab, and nothing goes that the user does not send again. A request that came while starting
  is asked once the version is taken: `accept` leaves the phase at Asking, as a reset's `init`
  does, so the composer is held for it (second review, 2026-12-02: it went to Idle).
- **A reply after its time is still read, and every timeout leaves a usable state** (review,
  2026-12-02). A request whose time ran out is kept (the newest 32), so a late reply is matched:
  a late Stop reply still puts cancelled text back, a late cancel still does, a late
  `initialize` still starts the tab, and a late rewind is said (a late files answer does not go
  on to the conversation). A late conversation answer gives the prompt's text back even when its
  card was closed or another took its place: into the box only if the box is empty, else kept
  one Ctrl+Z away (`Editor::keep_as_undo`, the draft untouched), and the notice says which (second
  review, 2026-12-02: with the card closed it was lost, and a draft typed meanwhile was pushed
  down by it).
  At the timeout itself: Stop is usable again (with a notice to press it again), a bubble offers
  Cancel and Send now again, a start says it got no answer.
- **A subagent's request does not hold the composer** (`Hold::Asked` only for the main
  conversation's); it still keeps the tab from being at rest.
- **Wakes:** every line but quiet and unknown ones wakes the window, coalesced to one pending
  wake; quiet lines are dropped in the reader thread and never reach the window.
- **The job object is assigned right after the spawn.** A program Claude Code started in its first
  milliseconds would escape the list; it starts its tools later.
- **What a hang's end may take, made safe** (review, 2026-12-02; `crates/stream/src/spare.rs`).
  "No visible window of its own" ended programs that do have one: a browser's or an Electron
  app's helper processes, `start cmd /k` under Windows Terminal (the window is
  `WindowsTerminal.exe`'s, outside the job), a windowed program whose window is not up yet, and
  the shell waiting on any of them. Now a process of the job is ended only when it is a console
  program (its image's subsystem), is Claude Code's own descendant through console programs of
  the job, its console is Claude Code's or a hidden one made in the tab's tree (its host found by
  `NtQueryInformationProcess`, `ProcessConsoleHostProcess`), and nothing below it is a windowed
  program, owns a visible window or has a console in a window. The process list is taken first,
  the window list 300 ms later (on a thread of its own, not the window's), and each process is
  checked to be in the job on its own handle (`IsProcessInJob`) before it is ended, against a
  reused pid. A process that cannot be read is spared: when unsure, a program is left running.
  A chain to Claude Code cut where a parent exited counts as Claude Code's own (second review,
  2026-12-02: `cmd /c start /b node server.js` or `bash -c "node srv.js &"` left the server,
  whose shell was gone, running forever after a hung tab's end): the job holds only Claude Code
  and what it and its descendants started, so a process of the job whose parent is gone (its pid
  not listed, or reused outside the job) is ended under the same rule (a console program, on
  Claude Code's console or a hidden one, nothing with a window at or below it); a parent still
  there that is spared spares what it started. Tested: the rule from process lists (`spare`);
  against real processes (`tests/child.rs`), the windowless grandchild and a `cmd /c start /b`
  orphan (which fails on the old rule); and a console window with the shell that started it
  spared (ignored, as it opens a window; run by hand on 2026-12-02: passes, and fails on the old
  rule, which ended the shell).
- **"The tab's program" is the terminal's `Term::program`, not `Tab::program()` at 38 sites.**
  A stream tab's empty `Term` holds the stream process, so `Term::running()` and `Term::pid()`
  answer for it everywhere at once. This keeps the change to files another branch edits at the
  same time to a few lines. The places that would type into a terminal refuse a stream tab
  explicitly instead: sleep (`tab_memory::sleep_hold`), handover in place (`in_place_target`), the
  screen-reading Chat loop (`progress_chat_tabs_with_reader`); automatic handover never watches one
  (`auto.managed` is false).
- **A stream tab drains only on news.** A stream tab costs the Chat tick one atomic read
  (`Link::has_news`) unless the process wrote something, plus a look at the session's timers once a
  second.
- **After the rebase on main's typing rule (2026-12-02, `1043d63`): the stream has its own wake**
  (`Msg::Stream`), not the terminal's. Before, a stream line woke the window as terminal output,
  which runs the Chat tick only for a terminal's rows, so a JSON tab's news waited for its 1-second
  timer or the next key. Now the wake reads the stream tabs at once when nobody is typing; while
  keys come it puts the read off to the tick after their frame (`defer_tick`, at most every 100
  ms), as terminal output is. No key runs any stream code but Send, Stop and the chips the user
  pressed; main's `identify_tabs` (lost terminals, the pid start-time check) looks only at tabs with
  a terminal, and a JSON tab keeps its own identity path (`stream_identity`); a handover opening a
  JSON tab takes no focus (it goes through the same `external_handover_attention`).
- **An unrecorded Claude Code version ends the stream tab with a notice** (switch Chat to the
  terminal and open the session again), instead of restarting it through the terminal by itself.
- **Closing a stream tab** (after the usual question while a turn runs): Stop, deny what is asked,
  close stdin, and end what is left after 8 s, on a thread of its own.
- **No Ultracode line in a stream tab's message** (the keyword does nothing there, Stage 0). Since
  2026-12-02 no tab appends it: the terminal's Ultracode is Claude Code's own `/effort ultracode`
  (DESIGN.md, "Ultracode").
- **Ultracode** (recorded 2026-12-02 with 2.1.333, Haiku; `tools/screen-recorder/stream/
  ultracode-effort.txt`, fixture `ultracode-effort`). `/effort ultracode` and `/effort ultracode
  off` sent as user text are answered at once, without a model request, by an `assistant` text and
  a `result` with the terminal's words ("Ultracode on (this session only): dynamic workflows on
  every task. Effort stays high.", "Ultracode off. Effort stays high."); the `get_settings`
  control request reports the state in its reply's `applied`: `ultracode` (in effect),
  `ultracodeRequested` and `ultracodeAvailable` (dynamic workflows on and a model that has it; the
  schema says hosts should offer an Ultracode control only while it is true).
  `apply_flag_settings` with `{"settings":{"ultracode":true}}` switches it too (seen once, not
  used). Built: the effort menu's Ultracode entry sends the `/effort` text, as the level choices
  do; `Session` asks `get_settings` when the host accepted the version and after every turn
  (`/effort ultracode` ends as one), and keeps `ultracode` and `ultracode_available` from the
  reply; the chip and the check mark follow it, and the entry is enabled while Claude Code says
  it is available (or it is on). No answer, or an older version without the request, leaves the
  entry "not known yet" and says nothing. The fixture keeps each `get_settings` reply to
  `applied`'s state fields: the whole reply carries the account's effective settings. The names
  are in `used.txt` (`[internal]`, not checked against sdk.d.ts); the stream check expects off,
  on, off (`compat::Expect::Ultracode`).
  An in-place handover keeps the same process and its Ultracode setting across `/clear`
  (owner, 2026-12-03). After Switch follows the new session, the handover is the next message.
  Its send is independent of the routine `get_settings` reply. A new-tab handover starts a
  fresh process with Ultracode off.
- **`fake-claude` is behind the `fake` feature**, switched on for the crate's own tests by a
  dev-dependency on itself; it is never built for the release.
- **A stream tab can exist before its process** (`StreamTab::waiting`, `Session::waiting`): one
  mechanism for the trust question and for restored tabs that start when shown. Nothing is
  written and no timer runs until it starts; a message said meanwhile is held by the session.
- **Enter on the trust question is Cancel, not Start** (review, 2026-12-02): trusting a folder
  lets Claude Code run there with its hooks and settings, so only a click on Start says yes.
- **The trust question's Cancel opens nothing and asks nothing again by itself**; Send (or a slash
  command) in that tab asks again, with the text kept. The question is a modal confirmation, not
  a card in Chat: it must be answered before anything of the folder runs. Switch's answer covers
  the folders below the one answered, as Claude Code's own trust does.
- **The demo trusts no folder** for the trust check (no stream tab opens in the demo anyway; the
  tests use it).
- **After a reset, a new transcript not written yet proves nothing**: sending goes on (the `init`
  named the new id), and the `derived-from` check runs once the file has lines. Only a record
  naming another session, or a file that has had lines for 10 s with no record, stops sending
  (review, 2026-12-03: counted from the reset before).
- **The saved `engine` never overrides the setting**: with the setting on "Through the terminal"
  every tab reopens through the terminal, as before JSON mode (the setting off must change
  nothing). With JSON on, a row saved as `terminal` stays a terminal, and a row saved in the
  Terminal layout stays a terminal (the layout decides the engine).
- **Each card answers the one request it was filled for** (review, 2026-12-02). The
  conversation's card is paired with its own call by `tool_use_id` (before, by kind: a second
  identical Edit could be answered by a click meant for the first), the card notes the request's
  id, and its revision changes whenever that id does, so a click, Esc or Close painted for one
  request sends nothing to the next. A request whose call the transcript does not show yet is
  drawn as the prompt card from the request alone, until the call is read. Only a plain
  permission request is drawn so with its Yes (second review, 2026-12-02: a question's Yes
  allowed it with no answers): a question or a plan (`AskUserQuestion`, `ExitPlanMode`), the
  conversation's or a subagent's, is answered only on its own card, the form or the plan, so
  until that card shows the prompt card says so and offers only No, which declines it. What the
  card shows (the command, the plan, the questions) and what a click answers with (a question's
  answers, keyed by its text) come from that same call (review, 2026-12-03: they came from the
  call pending last, so with two calls in one message the card showed the second call's command
  under the first's title, and a question was answered with the other one's text). The line that
  says the call waits for the card is that call's too (review 2, 2026-12-03). A background row's
  Stop names the task the row was painted for (the painter notes each row's task id), and a
  click painted before the list changed sends nothing.
- **A subagent's request waits behind the conversation's own card**: the prompt card shows it
  when no request of the main conversation is shown. It does not hold the composer.
- **A move is the sleep path with a flag**, not a path of its own: the same holds, the same clean
  end and hang rule, the same wake with its launch reservation and retries. The flag lets a shown
  tab sleep, wakes it as soon as the old process is gone, and skips the 20-second guard.
- **The Terminal layout of a JSON tab shows the empty terminal for the second the move takes**;
  the terminal appears when the wake has started it. No notice is drawn over it.
- **A terminal tab switched to Chat is not refused**: the layout changes as before (Chat over the
  terminal works), and the move happens only at rest. Switching the layout again tries again.
- **Only the permission mode is carried.** The model a session runs on after a `/model` typed in
  Chat, and its effort, are not known to Switch reliably yet (the model chip of Stage 4 will know
  them); such a session refuses to move, as it refuses to sleep today.
- **The model and effort chips send text, not `set_model`**: `/model` and `/effort` as text were
  seen to work and leave their result in the transcript, which the context and model chips already
  read; `set_model` would leave no trace there.
- **Pictures are encoded on Send**, on the window thread (PNG from the clipboard's DIB, then
  base64). Send is not a key in the box; a large picture can make that one press slow.
- **A JSON-mode mismatch is recorded in the marker as `mismatch`, like a screen mismatch; only
  a check that could not run blocks the marker** (review, 2026-12-02). A mismatch is a finding:
  it is reported once in the issue and the version is not taken (the marker does not say `ok`).
  A check that did not run whole found nothing either way, so the version is checked again on
  the next run. A step that did not finish (it timed out, was cancelled, or was skipped after one
  that did) opens no issue and writes no marker (second review, 2026-12-02: a screens recording
  that timed out skipped the names and JSON steps, and "Overall" read their empty results as a
  JSON error and opened a "screens changed" issue for a hang of the runner): "Overall" counts
  empty results (`unfinished`), decides the issue alone (`issue`, only when every step
  finished), and "Fail when a check did not finish" fails the job, so the version is retried.
  Found on the way: a lone empty result read as `ok` there (PowerShell takes an array holding one
  empty value as false); the job still failed on the timed-out step, so no marker was written.
  Tested by running the step's own script in PowerShell for each case (`recorder`'s
  `a_check_that_did_not_finish_opens_no_issue_and_fails_the_job_so_no_marker_is_written`).
  One exception since the third review (2026-12-02): the JSON recordings running past their
  step's limit after the screens and the names finished (the step's outcome `failure` with no
  result: `hang`) is said in the version's issue as "## JSON mode: did not finish", naming the
  script that was being recorded (`json-running.txt`, written before each script), once per
  version: an open issue's body is rewritten (no notification), a closed one gets the comment
  only when neither its body nor a comment says it yet. It still writes no marker and fails the
  job, so the version is checked again. Tested the same way, with `gh` stood in for
  (`a_json_step_that_hung_is_reported_in_the_issue_but_writes_no_marker`,
  `a_hang_is_said_once_per_version_and_other_reports_as_before`).
- **The stream expectations are a table in Rust** (`compat::expected`), not files under
  `tools/screen-recorder/stream/expect/`: they are a few facts per script, and the same code reads
  the fixtures in the crate's tests and the new recordings in CI.
- **CI records eight stream scripts, not all of them**: the ones whose facts the app relies on
  now. Scripts that need an MCP server, hooks, a second session or a kill stay for runs by hand.
- **The names check takes the last SDK package that names the version**; a version no package
  names yet is checked against the binary only, with a warning.
- **Each queued bubble has its own Send now and Cancel in JSON mode**, not one "Send all now":
  both requests name one message, and "Chat never sends more than the user asked" (owner). The
  terminal path's single Send now stays as it is. Send now keeps its name though it ends the
  running step (Stage 0); the bubble's note does not warn of it, as the terminal's does not.
- **Background jobs continue through an in-place handover** (owner, 2026-12-03). The same
  stream child receives `/clear` and reports into the new conversation. A handover into a new
  process keeps waiting for the old process's jobs.
- **Handover in place in a JSON tab has a step function of its own** (`in_place::stream`) beside
  the terminal path's, sharing its deadlines, link, offer and finish; the terminal path is not
  touched.
- **Workflows get no Stop of their own in JSON mode yet**: `stop_task` was recorded for a shell
  and an agent only; a workflow is stopped from the terminal or by asking Claude. Foreground agents
  are not listed either: Stop in the composer ends them with the turn.
- **The background card shows while background work runs**, as a terminal tab's does for its
  agents; in a JSON tab it lists shells too (a dev server keeps it in view until stopped).
- **`--demo-stream ARGS`** (hidden, with `--demo` only, also in release builds): the demo tab as a
  JSON tab over `fake-claude.exe` from the program's folder, to measure typing under a stream as
  main's typing work measured the composer (release, `--demo`). fake-claude is never packaged; a
  missing one is reported as an error in the window.
- **fake-claude's flood takes how often a line wakes the window and what its big line is**
  (`flood <per-second> <seconds> [big-bytes] [wake-every] [big-kind]`); the defaults are the old
  behaviour.
- **The baseline for the flood is a JSON tab with a quiet stream**, not the demo's own tab: that one
  is Chat over the terminal path, whose tick reads a screen, so it measures something else.
- **Switch's suggestions setting wins over the account's `promptSuggestionEnabled`** in JSON tabs
  (the variable, never an edit of `settings.json`): the user turned it on in Switch, and the
  account's own setting is about the terminal's input line. Off, Switch passes nothing, so the
  account's setting is all there is.
- **A suggestion uses the terminal path's next-prompt chip** (`popups.next_prompt`, Tab, a click),
  not a new control: the same look and the same rule (it fills the box, it never sends).
- **Restore defaults on the Chat page resets only the chips and own commands**: it kept the four
  other settings by name before and so reset the trusted folders (and would have reset the
  suggestions); now it keeps everything else.
- **Rewind goes in the running process (`rewind_conversation`), not by a restart with
  `--resume-session-at`.** Both are Claude Code's own means; the public one needs the process
  ended and resumed (a move's machinery, the 20-second guard, a cold start) and is ignored by an
  interactive `--resume`, while the internal request rewinds in place in milliseconds, checks that
  Chat has seen everything (`last_seen_user_message_uuid`), gives the prompt's text back and writes
  the rewind to the transcript. Its names are in `used.txt`'s internal part, as Send now's are.
- **The newest prompt Chat shows is what Chat has "seen"**: the last prompt item of the
  conversation. A later message Claude Code holds (a turn by itself) makes it refuse; Chat says so
  and the user tries again once it shows.
- **"Summarize from here" and "Summarize up to here" are not offered** in a JSON tab: no request
  for them was recorded (`allow_summarized_target` is about a target inside a summary).
- **Files before the conversation**, in one click, as recorded; if the files fail, the
  conversation is not touched. The preview's file list is cut to three names and "n more".
  The other order was weighed (second review): Claude Code has no dry run for
  `rewind_conversation`, and whether `rewind_files` still finds its backups for a message the
  conversation no longer holds is not recorded, so the conversation first could leave the
  conversation rewound and the files not, with no way to check that beforehand. So Claude Code's
  own order stays, and everything that can make the conversation refuse is checked at the click
  before any file is touched: at rest, no background work, the newest prompt the one named as
  seen, no compaction after the message, the files' dry run unchanged. What is left cannot be
  checked from here (a message from another session arriving in the milliseconds between the
  two requests, or a transcript line Chat has not read yet): then the files are restored and
  the card says the conversation was not.
- **File checkpointing is turned on for JSON tabs only** (the variable in `launch::stream`): with
  the setting off nothing changes, and terminal tabs checkpoint by themselves already.
- **A cancelled message's text goes back into the box only on Claude Code's `cancelled:true`**,
  kept with the request because the `cancelled` frame comes first and takes the message out of
  the session's list. A picture in it is not put back (as for Stop).
- **A request Chat cannot read never interrupts a reset** (review, 2026-12-02): it is kept, as a
  readable one is, but the phase stays `Resetting`, so the reset's 10-second wait and its
  identity check go on and the next `init` is taken as the reset's new session. Once that `init`
  came, what was asked meanwhile is asked.
- **A one-off JSON opening (owner, 2026-12-03).** Shift+double-click on a Sessions row (the
  folder's default account) or the row menu's open entries while Shift is held ("Open in JSON mode as…" for an account)
  sets `Streams::json_once` around the launch; `try_open_stream_tab` takes it and opens a stream
  tab without asking the setting or the default layout (`stream_refused` with `once`), forces the
  Chat layout and marks the tab `StreamTab::once`. Everything else is a new JSON tab's: the
  version gate (an unrecorded version ends the tab with its notice), the trust question, the
  launch reservation, the marks. A session open in a tab already shows that tab unchanged, a
  terminal one stays a terminal. Not remembered: `SavedEngine::of` writes no `engine` for a `once`
  tab, the folder default is not changed, and a wake builds a new `StreamTab` (not `once`) only
  when the setting asks for JSON (`try_relaunch_stream_tab`), so with the setting on the terminal
  the tab restarts, wakes and relaunches through the terminal (in the Chat layout it was left in).
  The general per-tab memory already followed the same rule and is unchanged: a saved `json`
  never overrides the setting on the terminal (above), and `terminal` is never written. Where it
  cannot be a JSON tab (CLI sessions open outside the window, a marks file that cannot be written,
  a launch without account or folder) it opens through the terminal and the status says why.
  Tested: the double-click choice, Shift+double-click as the folder's account, the menu entry with
  another account through the cold-cache question, a session open in a terminal tab, the JSON tab
  with the setting on the terminal (Chat layout, started, saved without engine), restore and wake
  following the setting both ways, the marks fallback. **Never tried in the running app.**
  The New session dialog's **Open in JSON mode** (owner, 2026-12-03) is the same path for a new
  session: `new_session_now` with `json` runs its launch through `start_json_once` (shared with
  `open_json_now`), after `json_once_refused`; the done line says "in JSON mode" or "(not in JSON
  mode: why)", and a launch that fell back says so in a toast. The box is on the footer's left,
  shown only with the setting on the terminal, off at every opening (`NewSession::json` is never
  saved), the last Tab stop with Space, and quiet and ignored with the app on Desktop. The folder
  default keeps account and app as for any start. Tested: off by default and absent with the
  setting on JSON or in a folder-only picker, click and Space, the Tab order with CLI and Desktop,
  off again after Cancel and after Start, the demo's status with and without it, a real start over
  the fake (a `once` JSON tab in the Chat layout, saved without engine, setting and default layout
  untouched), the refusals, and the layout at 760×480. **Never tried in the running app.**
- **Slash commands Claude Code refuses in JSON mode are Switch's (owner, 2026-12-03).** The owner
  reported `/plan` answering "/plan isn't available in this environment." Checked in Claude Code
  2.1.335's own code (the installed binary): a typed name that is one of its built-ins but not in
  the non-interactive command set is answered that way (`cmd_unavailable_headless`), and
  `init.slash_commands` is exactly that set (user-invocable names; aliases are not listed but run
  where their command is listed). So after the first `init` a built-in of `commands::CLI_COMMANDS`,
  alias resolved (`commands::ALIASES`, from 2.1.335's table), that the list leaves out is refused
  in the composer and not sent; before it, only the recorded ones (`/rewind`, `/resume`,
  `/theme`, `/vim`) and `/login`, `/logout`. `terminal_slash_commands` is not this list: its
  schema calls it the commands whose look belongs to the local terminal, for remote menus to
  hide, and `/doctor` from it ran as a prompt; Switch still refuses those as before. What each
  does (`stream::slash`, `commands::json_command`; the line stays in the box):
  - **`/plan`** asks for plan mode by `set_permission_mode` with the chip's checks (a hold refuses
    it with its reason); nothing is typed, and the box clears as after a send. In plan mode
    already it says "Already in plan mode." (the CLI's words). **`/plan <text>`**: the CLI's
    `/plan` (`argumentHint: "[open|<description>]"`) turns plan mode on and then queries with the
    description; for a remote session it waits for the mode switch to be confirmed and then sends
    the description as a normal message. Switch does the same: the text goes as an ordinary user
    message (`say`, not `say_own`, also from a menu or a command of one's own: it is what the user
    asked for) only after the `set_permission_mode` reply says success (`StreamTab::plan_then`; the
    reply, not the later `status`, because the reply comes once the mode is set), at once when the
    stream already reports plan mode. A refusal, no answer or the process's end puts the whole
    line back into the box with the reason and sends nothing. `/plan open` and `/plan share` (the
    plan file in the terminal's editor, sharing) are refused; `/plan` with attachments is refused
    (send `/plan`, then the message with them), so nothing attached is dropped.
  - **`/rewind`** (and `/checkpoint`, `/undo`): rewind from the message, as before.
  - **`/resume`** (and `/continue`): the Sessions list is shown (`AppState::json_instead`), with
    a line saying to open the session from there.
  - **`/theme`**: Settings › Appearance opens (Chat follows Switch's theme; Claude Code's own has
    nothing to colour in a JSON tab).
  - **`/vim`**: Chat's box has no Vim mode. **Others**: "This command only works in the terminal, so it was not sent".
  The picker in a JSON tab lists `/plan` (with the version's list or before it) and leaves out
  the refused ones (before the list: the fixed ones). Terminal tabs are unchanged. Goals, nudges
  and handovers write their text directly (`say_text`, a launch's first message), never through
  this path. Tested (`view/chat/stream/tests.rs`, `commands.rs`): `/plan` writes only the mode
  request; `/plan <text>` writes the text once after the success reply, at once in plan mode, and
  puts the line back on a refusal or no answer; the refused ones send nothing and keep the line;
  `/resume` shows the Sessions list and `/theme` opens Appearance; aliases and listed commands
  still go as text; a terminal tab's menu and commands are untouched; the JSON menu's marks.
  **Never tried in the running app.**
- **Stop keeps the texts of the messages it may cancel with its request** (review, 2026-12-02):
  the recorded order is the same as for a cancel (`stop.jsonl` lines 54-55: the queued message's
  `cancelled` frame, then the Stop's reply listing it), so looking the text up in the session's
  list at the reply found nothing and nothing was put back. A message written after the Stop is
  still looked up in the list.

## 9. Risks

- **Almost nothing is proven in Switch's own environment yet.** The probe ran as a child session.
  Stage 0 comes before any design decision is treated as settled.
- **The move depends on an unrecorded fact** (a stream-written session resumed in the terminal).
  If it fails, the Terminal layout of a stream tab cannot exist and the design needs another
  answer. Recorded first.
- **Several things Chat needs are `@internal`** (naming a Stop's turn, sparing background work,
  Send now, the lifecycle frames). They can change without the type file showing it. The binary
  scan and the recordings cover them; a version that fails them is not taken.
- **Two engines, more code, until Stage 7.** The fallback must not be touched by the JSON work.
  Stream tabs branch off per tab before the terminal code (section 4), and `Tab::program()` is
  the one shared change.
- **`-p` is not the interactive program.** Tool list, trust, hooks and queueing differ. Each
  difference found in Stage 0 is a line in this file.
- **The permission flag is hidden.** If it goes, nothing is asked and every call is denied
  silently (seen). The compat script catches it; at run time a turn whose call is denied with
  no request shows a notice.
- **A request Chat cannot read** blocks the turn. It is never allowed by default. The user can
  deny it or move to the terminal (if at rest) or stop the turn.
- **A hung process leaves programs behind or takes too many.** The rule "end what has no window"
  is a stand-in for "what shares its console" and is only as good as Stage 0's record of it.
- **Prompt cache cost of a move**, not measured.
- **Child windows**: tools started by a process without a console may flash a window. Not seen
  with the naming runs; to watch in Stage 2.

## 10. Questions for the owner

- **Q1.** Once JSON is the default, may Switch take a Claude Code version that passed the JSON
  checks and the terminal's `idle` and `input` recordings, but failed the rest of the terminal
  set (fallback not offered on it)? Proposed: yes.
- **Q2.** Next release: JSON as an option (Stages 0 to 3), or wait until it can be the default?
  Proposed: option first.
- **Q3.** Trust: Switch's own question for a folder Claude Code does not trust yet (proposed), or
  start such a folder in the terminal once and let Claude Code ask?
- **Q4.** After the fallback goes: keep the one "input line is empty" read so terminal tabs can
  sleep and move back cleanly (proposed), or drop it, so that terminal tabs never sleep and
  moving back ends the program as closing a tab does?
- **Q5.** A message to a running subagent has no JSON equivalent found. Acceptable to lose it in
  Chat? ("Run in background" has one and is kept.)
- **Q6.** Rewind in place: build it on `--resume-session-at` and `rewind_files`, or leave it to
  the terminal and Branch?
- **Q7.** Next-prompt suggestions: worth an extra flag if it costs a model call per turn?
- **Q8.** Memory: the design opens restored tabs asleep, except the shown one, and starts each
  when shown (a wait of a few seconds on the first look). Say if they should all start at once
  as terminal tabs do today.
- **Q9.** Stop with queued messages: keep today's behaviour (they run next), or cancel them and
  put their text back in the box (`interrupt` with `cancel_queued`)?
- **Q10.** Stop and background work: Stop ends only the turn, and agents, workflows and shells in
  the background go on until stopped one by one (proposed), or Stop ends them too, as Claude Code
  does for a client without per-task stops?
- **Q11.** Plain Deny must send a sentence to Claude that you did not write. Proposed: the fixed
  text "The user denied this tool call." and the turn stops, as the terminal's "No" does. Or
  another text, or Deny always asks for a reason.

## Review answers

The review's 24 points were checked against the code, the probe logs, the binary's schema text
and the SDK package. All were taken, except these parts:

- **7, one detail.** `B/resume_tabs.rs:612` is `recheck_tab_identity` (rename, goal and handover
  checks), not saving tabs for restore. The fix is the same.
- **11, one of the two fixes.** `JOB_OBJECT_LIMIT_BREAKAWAY_OK` alone changes nothing: only a
  child started with `CREATE_BREAKAWAY_FROM_JOB` leaves the job, and nothing shows that Claude
  Code's tools ask for it. Taken instead: no kill-on-close at all.
- **12, the reason.** "5 × 680-950 MB" is the terminal's figure; a stream process is not measured
  (Stage 0 item 13). Lazy start is taken for restored tabs. A tab the user opens still starts at
  once, because they are about to type.
- **14, one claim.** `package.json` does name the CLI version (`claudeCodeVersion`, checked on
  0.3.334). The rest holds: `sdk.d.ts` has none of the `@internal` names, so they get the binary
  scan.
- **21, narrowed.** A `result` drops only the main conversation's asks. One from a background
  agent can outlive the turn and stays.
