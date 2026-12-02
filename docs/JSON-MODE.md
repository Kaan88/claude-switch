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
Design only, reviewed once the same day. Nothing here is built. The review's points are worked in; "Review answers" at the end lists what was not taken.

How sure each fact is:

- **seen**: in the probe on this PC with Claude Code 2.1.333 (about 15 Haiku runs). The probe ran
  as a child of another Claude Code session and inherited its variables (`CLAUDECODE`,
  `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ID`, the messaging socket, `CLAUDE_EFFORT`,
  the memory folder). Switch removes all of these (`C/launch.rs:33-62`). So no "seen" fact counts
  until Stage 0 has recorded it again through Switch's own launch.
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
  `--replay-user-messages` (echoes are not used, see section 3), `--prompt-suggestions` (until
  its cost is known, Q7), `--bare` (it skips hooks).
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
  - No `init` within 10 s, or a `derived-from` that names another session: `Reason::Identity`.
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
    ends one with a window.
  - If Switch itself dies, the pipes close and Claude Code leaves by the clean end. To record.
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
    Quiet,                      // thinking_tokens, rate_limit_event, keep_alive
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
- A message still in `sent` 30 s after the last frame, with no turn open, is shown as "Claude
  Code did not confirm this message". The tab stays not at rest, so nothing automatic runs, until
  the user dismisses the line.
- An `Ask` moves the phase to `Asking` until it is answered or cancelled. No answer means the
  tool does not run.
- **No stale asks.** A `result`, a Stop's reply and a reset drop the asks of the main
  conversation. An ask from a background agent (`agent_id`) stays until answered or cancelled.
  The process ending drops all. A click on a dropped ask sends nothing. To record: whether the
  CLI sends `control_cancel_request` in these cases itself.
- A reset follows "Identity" in section 2.
- A request of ours without a reply within its time (5 s; `interrupt` 10 s) is reported once and
  is not repeated by itself.
- `Malformed` on a `can_use_tool`: with a `request_id` the card offers only Deny and "Open in
  terminal"; without one the notice says Claude Code asked something Chat could not read.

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
- `leave()` closes stdin; `kill()` follows the hang rule of section 2.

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

`caps.rs` holds the only version-dependent code: the flag list (`flags_for`), and which optional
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
| Slash commands | Replaced | Sent as message text; they run in the CLI (seen: `/context`, `/model`, `/compact`, `/clear`). The picker lists `init.slash_commands` of the running version instead of the fixed table (`VC/commands.rs`, `builtins.txt`). "Needs the terminal", with the move offered, comes from the CLI's lists: a name in `terminal_slash_commands` (seen: doctor, color, focus, reload-plugins), or a built-in that this version does not list at all (seen missing: `/rewind`, `/login`, `/resume`, `/theme`, `/vim`). What the CLI does with those when typed anyway is to record. Switch's own `/config` page is unaffected. |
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
| Rewind | Dropped at first | `/rewind` is not listed headless. Branch (`C/branch.rs`) stays and covers "go on from here in a new session". Rewind in place with file restore needs `--resume-session-at` and `rewind_files` (Q6); until then "Rewind to here…" offers the move to the terminal. |
| Rename | Replaced | `rename_session` (seen) and `session_title_changed`. `VC/rename.rs`'s typed `/rename` staging is removed. |
| Compact chip, Clear chip | Kept | `/compact` and `/clear` as text, with today's confirm dialogs. Compacting is shown from `system/status`. `/clear` resets (section 2). |
| Handover into a new tab | Kept | Summary building and the pipe (`B/handover_pipe.rs`, `B/compact_open.rs`) unchanged. The first message goes to stdin instead of argv. `--allowedTools=Read(<file>)` and `--agent` stay flags. |
| Handover in place | Replaced | `/clear` with a uuid; the reset that names that uuid; the next `init` gives the new session and its transcript confirms the parent; then the first message. The Clear, Follow, Prompt, Sending stages of `B/handover_in_place.rs` shrink to these exact steps. The one authorized Read of the handover file is answered by the same authorization as today: the `Ask` must be `Read` of exactly that file, once, in that turn; anything else is shown to the user. The handover skill as text (`/switch-handover:switch-compact`): to record. |
| Auto handover | Kept, from Stage 5 | The watcher only sees `term.running()` tabs today (`B/auto_handover.rs:1272`). Until Stage 5 a stream tab is started without `DISABLE_AUTO_COMPACT`, so Claude Code compacts by itself and the tab cannot run into the context limit; the setting's page says auto handover does not cover JSON tabs yet. From Stage 5: the variable, the transcript sample, the threshold and the rollover hint files as now. It never starts while background work runs. Whether hooks from `--settings` run under `-p`: to record (`--include-hook-events` shows it). |
| Usage popup and warnings | Kept | Separate OAuth read. `rate_limit_event` and `result.usage` are ignored. |
| Context chip | Kept | From the transcript as now; `/context` as text for the table. |
| Working line | Replaced | "Working" with time counted from the turn's start, "Retrying (n)" from `api_retry`, "Compacting". Lost: the CLI's own word and its token count. |
| Next-prompt suggestion | Dropped at first | `--prompt-suggestions` exists; not passed until its cost is known (Q7). |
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
