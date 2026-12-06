# Where this stands and what is next

Written 2026-11-26, when work was stopped for the night. Read `DESIGN.md` first.

## State

- `crates/core`: session index, launch safeguards and incremental transcript reader. Real-data and
  manual timing checks are ignored by the ordinary workspace test run.
- `bins/claude-switch`: terminal tabs, session view and clipboard/file attachment input.
- The toolkit (`markdown-shared-rs`) is a git dependency pinned to a revision of its `main`; raise the
  revision in `bins/claude-switch/Cargo.toml` to take a newer toolkit. A new pin must also be audited
  and added to `$reviewedGit` in `tools/write-third-party-notices.ps1` (licence still MIT, no new
  embedded files in the crates Switch ships), or the release run stops at "Unaudited git source"
  after the build, as 0.1.2's first run did. The script needs PowerShell 7 (`pwsh`).
- Released: 0.1.2 on 2026-11-27 (tag `v0.1.2`, items 22, 47, 49, 53, 56, 59, 61, 63-72 and the Chat
  cards) and 0.1.3 the same day (tag `v0.1.3`, items 73-77 and the Chat send gate rebuilt from the
  screen; CHANGELOG.md). Toolkit work is finished for now (owner, 2026-11-27): item 32 (fonts) and
  item 62's single-opacity option wait for it. OpenCode tabs (59) were tried by the owner and run
  well; nearly everything else in 0.1.2 and 0.1.3 has not been seen in the running app.
- Build: `cargo build -p claude-switch`.
- Hidden flags for trying things: `--demo`, `--theme light|dark`, `--shell <program>`, `--type <text>`,
  `--sessions-tab`.

- In 0.1.3 (2026-11-27): Chat's readiness from the screen, `TERM` for Claude tabs, held drafts, the
  question and permission cards from the screen, typed answers, denied permissions, the take-back
  after an early Stop (DESIGN.md, "What counts as ready", "Questions", "Renderer", "What still needs
  the terminal"). Checked by tests over screens recorded from Claude Code 2.1.332 and two review
  loops, never in the running app: the first things to try there are a plain send in a resumed
  tab, a send while a turn runs, Stop right after a send, a question from Claude, and a pasted
  picture (its marker was not recorded). A new Claude Code version is checked with
  `tools/cli-compat.ps1` (by hand) or the `cli-compat` workflow (needs the `CLAUDE_CODE_OAUTH_TOKEN` secret, or `ANTHROPIC_API_KEY` as the
  fallback).

## Review later: the Chat redesign (released in 0.1.5 unreviewed)

The ten changes of the redesign study (branch `design/chat-redesign`, `docs/chat-redesign.md`) were
built by one agent (merge `d2deea0`) and released at the owner's word before a review (owner,
2026-11-28). A read-only review found twelve issues; all were fixed on `feature/redesign-fixes`
(cards that fit or scroll, a card on a new session, the task progress below 900 px, Stop's own
slot and turn check, "Run in background" without its line, the question's measure and mark, the
code header's patch, Esc under a card, the older cards' layout, per-frame work, copied spacers),
with queued messages and Send now (Claude Code's Ctrl+X Ctrl+S).

A second review (2026-11-30) exercised the painted cards at 500 px and wide, in light and
dark. It found clicks surviving a change of turn or card, permission rows counted without
being shown, and long grant labels hiding their scope. The regression tests and picture
fixtures now cover these. Start a live pass with the subagent permission card in a short
window, two identical queued drafts, and Stop held while a turn ends. Still to do:

- Never tried in the running app or in a real session: the banner read on the empty state, the
  patch on real edits (diff line numbers), "Run in background" on the working line, queued
  messages and their Send now (recorded only through `recorder compat`), a card scrolled under
  its pinned foot.
- Drawn 2026-11-28 (`chat_shots`): a form built from the transcript's pending call (`form-tabs`,
  `form-submit`) and the rewind card's choices (`rewind-choices`, the recorded choices screen
  read by Chat's own rewind step; looking at it found the list flush against the rows above it,
  now apart). Neither tried in the running app.
- Decided, to confirm by the owner: typing while a card is docked still goes nowhere (the card
  says so once); Stop is a small square in its own slot beside Send whenever a turn runs; Chat's
  side padding is 28 px, 12 px under a 560 px column; code blocks sit about 40 px lower (header
  drawn in a spacer, the renderer is an external crate); the Session view keeps its strip and its
  tabs; a cut command well says how many lines are only in the terminal.
- Not done: the cards' parts are built each frame (the question's measure, the costly part, is
  cached); the code header still hides the renderer's own language label with a patch (in the
  box's colour, only in the band the renderer keeps free of code, never over a selection) as the
  renderer has no setting to leave it out.
- Not updated: the README's screenshots, this file's Chat items.

## Review later: CPU and memory (2026-11-29, for 0.1.10)

Found while 0.1.9 was being reviewed. The CPU part was approved by the owner on 2026-12-01 and
built on `perf/cpu-1201` (c80ea25, e911309, 28d2bfc, a5986e3, e317237); the memory parts below
are still options for the owner.

**Switch's own CPU.** Sampled 5 minutes (read-only, every 15 s, build 0.1.8 + goal branch, 6 tabs):
about 8 % of one core on average (1.4 to 20.7 %), almost all on the UI thread; workers under 0.1 s
per 15 s; private memory flat at 263 to 269 MB; handles about 900, threads 30 to 39, stable. Code
analysis (cc-opus, read-only) named the causes, most likely first. Timings below are from
`view/chat/perf_tests.rs` (debug build, run by hand with `--ignored perf_`), not from the GUI:
the window was not launched, so frames per second before and after were not measured.
- Done (e317237): every frame ran all per-tab ticks inside layout and the tick asked for the next
  frame from inside the draw. The tick (`session_tick`) now runs after each input event, message
  and terminal output that leads to a frame and at the wakes it sets; never in a draw. One tick of
  Chat's gate over a tab costs 8.4 ms (debug); before, every frame paid it (caret blinks and other
  animation frames included) and an output burst paid it at least twice (the output's tick, then
  the frame's), now once. Left, with why:
  - Screen text cached by a change counter: the gate's tests (and the screen recordings they use)
    put screens into `term.screen` directly, so a counter moved only by `Term::feed` would serve a
    stale screen; it needs every screen write to go through one place first. Where a tick's 8.4 ms
    go (debug, one tab): the gate's decision 2.7 ms, made twice (again in
    `advance_submission_in_tab`, 2.7 ms), the question card's sync 2.6 ms, `screen_asks` 1.9 ms,
    the next-prompt read 1.0 ms, the rest under 0.3 ms each. Making the decision once per tick
    would be the next cheap step.
  - The damage is still ignored but in one case: a frame repaints the whole window (the host clips to the damage), except a typing key's frame of Chat's message box field (2026-12-02, "Composer-only repaint").
    Drawing only the damage touches every draw path; not started.
- Done (a5986e3), in part: stats for the selected session re-read the whole transcript whenever it
  grew, every 5 s, cancelling the count before. Now at most every 30 s, only while the details
  panel shows; the counts shown stay meanwhile and when a count raced an append. Not done:
  incremental counting by offset (the count's state, the sets of message and tool ids, would have
  to be kept per file; left until a 30 s recount proves too slow).
- Left (smaller): `attention_tick` and the tray sync still run on every event (their settings read
  is cached now); `poll_running` still clones the config and the session map every 5 s. Not
  measured; small next to the above.

**Switch's own memory** (not leaking): 10,000 scrollback lines per terminal (`term.rs:18`, about
25 MB per full terminal at 160 columns); a 48 MB decoded-picture cache per model
(`view/model.rs:345`); conversation items held twice (worker `View` and UI `Model`) and never
trimmed. Options: less scrollback, one shared picture cache, drop the model of a tab hidden for a
long time.

**Claude Code processes' memory** (the real cost). Measured 2026-11-29 (private bytes): 6 tab CLIs
714–964 MB each (about 5.1 GB), 8 headless `claude -p` workers 448–663 MB each (about 4.6 GB, all
live jobs), one opencode bridge per tab about 65 MB, Switch 265 MB. About 450 MB is the floor of any
`claude.exe`; only fewer live processes save much. Ideas from cc-fable (high, docs and code only,
nothing measured by it), best first:
1. Sleep idle tabs: end the CLI after N idle minutes and restart with `--resume` on focus or send;
   0.7–0.95 GB per tab. Never while a turn, background agents, shells or MCP jobs, a question, an
   active goal, a handover, or terminal typing is open, and also not with state that lives only in
   the process: `/loop` and cron wakeups, Monitor watches, "allow for this session" permissions,
   `/add-dir` folders, an unsent draft in the CLI. Also trigger on size (an idle tab above about
   900 MB).
2. Lower the bridge's `OPENCODE_MAX_CONCURRENT` (10, machine-wide, `server.mjs:194`) to 4 or 5, or
   admit a job only when enough memory is free; about 2.2 GB less at peak.
3. Same-account jobs as in-session subagents instead of worker processes: about 0.5 GB per job
   (likely, not stated in the docs).
4. Freeze idle tabs: suspend, then trim the working set; frees 0.7–0.9 GB of physical RAM per tab,
   not commit; instant resume. Risks: suspended while holding the `.claude.json` lock, MCP children
   see a silent peer. Untested: trim one idle tab by hand and watch it regrow.
5. One shared MCP bridge for all tabs (a small stdio shim per tab to one node bridge over a named
   pipe; the bridge reads the account from its environment, `server.mjs:171-172`): about 325 MB.
6. `BUN_OPTIONS=--smol` (and other Bun GC knobs): 0–100 MB per process, reports disagree; A/B one
   worker job.
7. Not worth it: lighter worker flags (under 30 MB; `--bare` breaks subscription login); a job-object
   memory limit (Bun does not shrink, the process dies; only a fuse against runaway leaks).
For a heap breakdown: `/heapdump` in an old and a fresh tab (it contains the conversation and
credentials; keep it local).

**The bridge** (separate project): nine jobs show "running" for 1 to 2.5 days with no output and no
process, eight of them with their owner session gone (`list`, 2026-11-29); the bridge
detects "owner GONE" but does not close the job by itself.

## Left from the 0.1.9 reviews (for later)

Found in the reviews of 0.1.9 and left on purpose; none is a regression.

- **Handover pin**
  - Done (branch `fix/left-019`, 2026-12-01): the "ghost pin" when a new tab never writes its
    session (the reservation is taken back when the tab ends with no transcript; one left by a
    window that closed or restarted first can still stay), and the misleading "pinned" notice
    after a failed in-place save (it now says the pin's move is not saved yet).
  - b6f0588 had no second review.
- **Goal**
  - Done (branch `fix/left-019`, 2026-12-01): a slash command typed during the reminder's turn
    no longer costs one reminder, nor do two deliveries before the read.
  - By design, not to change: a pending ScheduleWakeup holds nothing. A wake-up may be hours
    away and the reminder's WAITING is already its answer; holding for it would stall the goal
    (DESIGN.md, "Background work").
  - By design, not to change: background-task holds can last up to ten minutes. Each task has
    its own ten-minute wait, after which the goal pauses with a note rather than prompting Claude
    to poll; Resume checks again (DESIGN.md, "Background work"; CHANGELOG).
  - The fixes in 76da506 had no second review.
- **Blocked list:** 14dcaa5 had no second review. The layouts still to record are already listed
  in this file.
- **Accounts**
  - Done (branch `fix/left-019`, 2026-12-01): the compat script's `project_name(work)` named the
    wrong folder for an 8.3-style `%TEMP%` path; the work folder is now resolved to its long path
    first, with a test that makes a real 8.3 name.
  - Not yet run: the `memory-write` and `symlink-write` recordings, and the in-app memory save as
    a further account.
- **Handover:** the "Handover waiting" bar, the tab mark and the close confirmations were never
  opened in the running app.

## Completed follow-ups

- **Live checks** (done 2026-12-04 on `live-checks`, Claude Code 2.1.335, haiku): `rename_session` sent
  during a turn is answered at once (5 ms; fixture `2.1.335/rename-turn`), so `REPLY_TIME` stands; a
  session at the share root `\\localhost\C$` writes the cwd `\\localhost\C$\` and the folder
  `--localhost-C--`, as Switch's slug gives (test added); the limit notice forms and Claude Code's
  continue text were checked from the binary (`limit::TEXT` now its wording), and its own continue is
  armed only by the interactive screen, never in a `-p` run.
- **Continue after a limit** (done 2026-12-04 on `s-limit`, behind Settings › Chat › "Continue
  after the usage limit", off by default): a terminal or JSON tab stopped on the usage limit
  continues by itself two minutes after the reset when Claude Code's own continue is off and the
  stop was seen before its reset (a stop first read later offers Continue); a running goal's
  reminders wait and then are the continue; Cancel, and no second continue when the limit hits
  again with nothing done, both kept per session in marks. DESIGN.md, "Continue after a usage
  limit". Not checked against a recorded limit notice.
- **"Open in JSON mode" on the handover dialog** (done 2026-12-04 on `s-handover`): New session's
  one-off box on the Compact and open review (Alt+J), shown only on the terminal engine, off each
  time, quiet with in place, ignored by In OpenCode; a new tab's handover then opens as a one-off
  JSON tab (`start_json_once`). The Review handover window is the same dialog. Not seen opening a
  real JSON tab (needs a Claude Code session).
- **A manual handover keeps the session's agent** (done 2026-12-04 on `s-handover`): nothing knew
  which agent a session ran as, so a new tab started with the Settings default or plain Claude.
  Claude Code records it as an `agent-setting` transcript record (`sessions::agent_setting`); the
  Compact and open dialog and `compact --open` (so `/switch-compact`) now preselect it before the
  Settings default, checked against the target account and folder, and say when it is dropped. The
  dialog's note says In OpenCode starts without it and in place keeps it. JSON tabs pass `--agent`.
- **An in-place handover keeps the Details panel open** (done 2026-12-04 on `s-handover`): the
  panel opens by itself while the session has something to list, and the tab following `/clear`'s
  new, empty session closed it. Following another session now holds an open panel open on the same
  tab (`Chat::keep_side`), and the sections the user folded stay folded across the new transcript.
- **A stopped automatic handover no longer also opens the handover dialog** (done 2026-12-04 on
  `s-handover`): a JSON tab's in-place handover stopped because Claude Code was not at rest set the
  tab to ask with the dialog, which opened at the next poll over the card. It now keeps the saved
  summary and waits for rest, in front as behind (`rest_blocker`), then rolls over with it.
- **The row menu follows Shift for JSON mode** (done 2026-12-04 on `s-menu`): with Shift held, the row
  menu's "Open in CLI" and "Open as…" read "Open in JSON mode" and "Open in JSON mode as…" and open in
  JSON mode (they follow Shift live while the menu is open, through `ModifiersChanged`); "Open in
  Desktop" goes quiet meanwhile; the separate "Open in JSON mode as…" entry is gone. Shift+double-click
  unchanged. Test over the menu items; not seen in the running app.
- **Folder paths in Chat are links** (done 2026-12-04 on `s-chat`): a folder written quoted, with a
  trailing separator, as `\\?\` or with forward slashes links when it exists on a local fixed volume
  (anywhere when absolute; in the session folder when relative and ending in a separator), in
  messages, answers and tool rows (summary, command, result); a click opens it in Explorer,
  Ctrl+click shows it in its parent. Decided: opening a folder starts nothing, so it is not held to
  the session folder as files are. A command's text now also links web addresses. Not seen on screen.
- **A question card shows whole descriptions and keeps its size** (done 2026-12-04 on `s-chat`):
  a choice's description is wrapped under it at its list's width (beside a preview or not, in JSON
  and terminal tabs; a short window still drops descriptions first), and a question's card keeps
  the tallest height it had until it is answered, its foot at the bottom. Not seen on screen.
- **A sent message no longer stays queued** (done 2026-12-04 on `s-chat`): Claude Code records a
  pasted picture as "[Image #3]text", with no space after the marker, so a message with a picture
  never matched its bubble (nor its entry); the markers are now taken off first. Send now writes
  only Claude Code's own key, so it sends nothing again. Not tried in a live session.
- **The model chip follows `/model`** (done 2026-12-04 on `s-chat`): the reply's backticked
  forms ("`Opus 5.5` for this session only", "… and saved as your default", "`sonnet (claude-sonnet-5-5)`")
  were not read as a model; a JSON tab now takes the reply from its stream (replayed record or local
  command), before the first message too. Not tried in a live session.
- **Handover progress card review follow-ups, part** (done 2026-12-04 on `fu-handover`): a harmless
  sample again shows no stopped card (only giving up leaves one), Open on a handover's source sets
  the details scroll only when the details show, DESIGN.md notes the `launchPercent` an older
  Switch leaves; tests for the note's check and time on the card, the RetryAuto card, Dismiss
  (`dismiss_handover_card`) and Open when the source is gone. The two-tab card and two tests stay.
- **Rollover-with-running-work review follow-ups** (done 2026-12-04 on `fu-handover`): one
  `rollover_in_place` for the hook's line and ask, the composer's ask and its card; a "Checking for
  background work" phase while scanning and the work named when paused; a new process's ask waiting
  for jobs shows the background card; a running turn no longer restarts the wait and its pause
  clock; while work is open only a marked hook answer is the note; a kept note is dropped once a
  user prompt starts a later turn; rebuilds for job reports back off (30 s doubling to 16 min); a
  JSON-tab goal reminder test under `held`'s stream gate. DESIGN.md, Rollover, says so. Two test
  gaps stay in their section.
- **Panel running-highlight review follow-ups** (done 2026-12-04 on `fu-handover`): an in-progress
  task from a rewound turn does not count as running while its parent runs (decided, DESIGN.md,
  rewind); tests for that and for the Agents badge dropping when the last MCP task or workflow
  ends (`view/model.rs`).
- **Monitors review follow-ups** (done 2026-12-04 on `fu-handover`): carried monitor rows sort
  running first; running monitors counted from the root reader while a subagent is selected
  (`Update::root_shells`, `RunningCounts::root_monitors`); an error event ends `awaiting_monitors`;
  the line shows the two-hour time while carried monitors are read and the background line when a
  shell also holds; a /resume'd transcript is reread only over a 4 MB tail window; the text
  fallback reads "1h30m"; the "History" heading is in DESIGN.md.
- **Waiting-goal nudge review follow-ups** (done 2026-12-04 on `fu-handover`): due time and
  "It is now" from the real wall clock (`Waiting::due`/`prepare` take it; `goal::wall_now`), a
  weekday or date when the time is not today, "nudge due, held: <hold>" for a due nudge the gate
  holds, Settings takes 0 as Off and shows the saved value after a refused one, durations read
  "40-minute", "30+ min", "1h30m", "an hour" and single-letter units in lower case only; the
  delivery test runs with nudges off. DESIGN.md, Goal, says so.
- **Quiet handover rename review follow-ups** (done 2026-12-04 on `fu-handover`): the reply wait
  takes the tick's time (`AwaitReply::new(.., now)`), a rename restored without a completed
  handover finishes with no status once confirmed, a tab rename no longer clears the handover's
  wait, `/rename` is compared trimmed, the safe misses are in DESIGN.md (Handover, rename), and
  core tests cover `rename_reply`, `rename_started`/`rename_confirmed`, the `local_command` record,
  ANSI and two-block replies and `Marks::handover_rename` with missing or mistyped fields.
- **Fresh compatibility recordings** (done 2026-12-04 on `compat-336`, CI run 47306198892 with
  Claude Code 2.1.336 and `plan` by hand with 2.1.335). The six empty-input queue states keep the
  dim hint (now fixtures, `recorded::QUEUED_EMPTY`), with Stop and Send now read on each; three
  dim it word by word with plain spaces, which `shows_lines` took for a typed draft, so
  `dim_input` now lets plain blanks through. `/context` writes the coloured grid under the styled
  launch (`context.expect` asks for colours only; the grid is a fixture, `grid/context_336.ansi`).
  `symlink-write` made the junction and caught the manual-mode prompt, its clipped and regrown
  forms and the declined state (fixtures, checked against the expect file by
  `the_recorded_fixtures_read_as_their_scripts_expect`). The JSON scripts plain, sends,
  permission-allow, permission-deny, question, picture, clear, stop and rewind (2.1.336) and plan
  (2.1.335) are stream fixtures, all passing their expectations.
- **JSON review follow-ups** (done 2026-12-04 on `fu-json`): the Auto mode, terminal switch, tab
  fixes and handover rename reviews' items, three of the version gate and MCP cards review, and the
  updaters review's flood test. The mode chip skips Auto only when the settings turn it off (the
  `auto_mode_settings` error code, or `get_settings`' `disableAutoMode`), clears an earlier refusal's
  notice before the next change, and a `/clear` forgets it; JSON-MODE.md says so; `redact.py` gives
  `user_output_styles_dir` one spelling. Terminal switch: a move held by background work says so on
  the tab after `LEAVE_WAIT`; only backgrounded agents take Stop out of the dialog (no test: the pane
  model's agents come from subagent files); the dialog goes and the switch happens when nothing
  holds it any more (decided: the user asked for the switch and the dialog only said "not yet"); the
  wait looks every 5 s once the turn is over; a hidden tab's notice waits until shown; the shown tab
  does not switch within 3 s of a key; a final `task_updated` (`patch.status`) ends background work;
  an asleep JSON tab's chip says "Terminal" without a drawer. Tab fixes: absolute non-verbatim
  folders go through `std::path::absolute`; a volume GUID path keeps its prefix (checked: stripped,
  it would be relative); closed-request markers go with a deleted session, older than 30 days are
  pruned once per run, and none is filed after an identity loss. The expanded MCP card is muted
  again (decided: its lines are facts like the shell and workflow details, as before the change;
  no test for a colour); only `mcp__workers__run` gets a `WorkerCall`; a new process clears an
  earlier version refusal. Handover rename: waits only behind a job that may target its session;
  a rename for a session the process does not run finishes with a reason; `Drained` is
  `#[must_use]`. The flood test waits for the fake's end (it now exits with `exit`) and counts the
  end's two wakes.
- **Follow-ups of the panel, agents and worker-output reviews** (done on `fu-chat`). Panel: hiding
  the Session view, a click on the panel scrollbar (it closes the slash picker and popups) and a
  drag ended by a tab switch no longer leave a grab, an open picker or a stuck drag. Agents list:
  the MCP card's arrow expands within 28 px of its edge, expanded rows are looked up without
  cloning ids, `claude.ai` server names collapse and trim underscores like Claude Code's, and the
  stream crate carries its own small MCP-launch matcher (a test keeps it equal to the core's; core
  is now a dev-dependency only). Codex worker output: a read that fails again and again backs off
  (1, 2, 4 ... 30 polls), a log with more waiting is read on at once, a huge record across the
  window start is skipped when eight records follow it, and a preview cut does not begin with an
  orphaned combining mark. Terminal Chat's effort panel: a wheel report closes the panel with the
  checked Esc, the editor's menu and the chip's × follow `editor_locked()`, and a draft sent into
  the panel saves no screen report. A sent message with a link or code in it links every existing
  file of its row, not only Markdown.

- **Chat's effort choices apply to this session only** (owner, 2026-12-02; done 2026-12-02 on
  `ultracode`). Claude Code 2.1.333 saves a typed `/effort <level>` as the account's default
  ("saved as your default for new sessions", `effortLevel` in its `settings.json`); its `/effort`
  panel's `s` sets the level for the session ("Set effort level to high (this session only)",
  nothing written; recorded with session-only keys only, settings files compared before and
  after). Terminal tabs: the effort menu, and `/effort <level>` sent from Chat's box (its inline
  choices fill that), open the panel through the gate (`/effort`), move its marker one Left or
  Right at a time while reading it (`screens::effort_panel`), press `s` at the level, and wait for
  that reply; a panel that does not follow, offers no `s` (Ultracode toggled in it) or gets no
  reply is closed with Esc and says why (`submission/effort_step.rs`, tests over recorded panels).
  Typing in the terminal itself stays Claude Code's own. JSON tabs: print mode already answers a
  typed `/effort low` "(this session only)" (fixture `commands`; Claude Code builds that wording
  from the same flag that decides whether to save), so the text stays, and the chip reads the
  applied level back from `get_settings` (`applied.effort`); `apply_flag_settings` with
  `effortLevel` also works for the session (recorded) but turns Ultracode off unless sent with it,
  so it is not used. Compat: the new `effort-session` script (panel, one Right, `s`) passed 3 of 3
  against 2.1.333 with no settings change; `commands` needs no change, its `/effort low` being
  session-only in print mode (the note here that it saved "low" was wrong). Second review
  (2026-12-02): an effort chosen while the prompt settled (or right after a model) was parked by
  the gate, refused by the step's own lock and ended "no panel"; the step now types `/effort`
  itself once the gate lets a command go. A panel Chat cannot read is closed only when it looks
  like one, else the box says to press Esc; Esc waits for a window that takes writes; arrows are
  encoded for the screen's modes; `/effort` matches in any case and spacing, and Send anyway or
  Send now never paste a level line. The former in-place handover off command and its retry
  were removed by the owner's 2026-12-03 decision (DESIGN.md, "Ultracode"). `effort-ultracode`
  records it while already off (13 of 13, `effort-session` 3 of 3, no settings change). Third
  review: the queued step counted in the gate's lock, so a command the gate had parked (a model
  chosen right after a turn) was refused and its refusal cleared by the effort's success. A queued
  step now holds neither box nor gate and waits behind parked commands, the queue, other sends,
  a reply being read and a running turn; it clears only its own line, never another's notice; a
  level with attachments is refused as Send refuses it, a shell line is left a shell line,
  `/effort auto` and other words that would save the default are refused, and an Esc the screen
  refuses says to press it in the terminal. Not seen in the running app.
- The `kweb` Haiku effort the first round's probe saved was carried by Switch's settings sync to
  the other three accounts at 10:10:21 on 2026-12-02; the owner's restore of `kweb` was carried to
  `idiot` and `kaankasim` at 11:29:30. At 11:32:30 the first account's `settings.json` also got
  `modelSettings/claude-opus-5-5/effortLevel` medium → high, not from these probes (which used
  `kweb` and Haiku only): likely a typed `/effort high` or a Chat effort choice before this fix.

- **Chat's Ultracode drives Claude Code's own Ultracode** (owner, 2026-12-02; done 2026-12-02 on
  `ultracode`). Recorded first with 2.1.333 and Haiku in a scratch folder (`tools/screen-recorder`,
  the `kweb` account): in the `/effort` panel Tab toggles "Ultracode  on/off" (the panel then adds
  "Ultracode: dynamic workflows on every task" and its footer says "Enter to use this session
  only"), `s` applies it for the session; `/effort ultracode`, `/effort ultracode on` and
  `/effort ultracode off` do the same as text. The reply is "Ultracode on (this session only):
  dynamic workflows on every task. Effort stays <level>." or "Ultracode off. Effort stays
  <level>.", in the terminal and in the transcript's `<local-command-stdout>` (the note here that
  it is written nowhere was wrong for the reply; the state itself is in neither settings file).
  Afterwards the screen says it in two places: the effort indicator at the right end of the row
  under the input (`◐ medium · ultracode · /effort`, `● high · /effort` when off; a usage notice
  can stand in its place) and, in a session without a name, the input's top rule
  (`──── ultracode ─`, plain when off; a named session shows its name there either way). The
  logo gets a purple wand. A level set while it is on keeps it on; a resumed session starts
  without it although its transcript's last reply says on; JSON mode answers the same text and
  reports the state in `get_settings` (JSON-MODE.md, "Ultracode"). Done: the effort menu's
  Ultracode entry sends `/effort ultracode` or `/effort ultracode off` through the send gate and
  expects one of those replies; its check mark and the chip follow the screen (indicator, rule,
  reply), nothing is appended to messages (the keyword line, its queue matching and the wake
  carry-over are gone), and the effort chip's label and dots turn purple while it is on (`look::ultra`,
  Claude Code's own `effortUltra`, #af87ff dark and #8700ff light, raised to 4.5:1 on the chip's
  ground; tested for both themes and the hover fill). JSON tabs: the same text, the state and
  availability from `get_settings` (asked at start and after each turn; JSON-MODE.md, "Ultracode";
  new stream script and fixture `ultracode-effort`, a session test, an app test over the fake
  process, `recorder stream-check` and `recorder names` passed). Claude Code keeps Ultracode
  over `/clear` (recorded in terminal and JSON). Since the owner's 2026-12-03 decision, an
  in-place handover carries that setting through to its first message. A new-tab handover starts
  a new process without it. New compat script `effort-ultracode` (panel and
  both commands, 9 states) passed against the installed 2.1.333; seven redacted screens are
  fixtures with reader tests. Not seen in the running app: the menu entry, the chip's purple and
  the round trip were tested over recorded screens and a fake JSON process only.
- **The toolkit tab compacted by Claude Code** (owner's question, 2026-12-01; answered 2026-12-02
  on `ultracode`). By design, not a bug: the tab's process was resumed at 22:58 (the transcript's
  `deferred_tools_record` right after "resume") and ran on, never restarted, past the evening's
  first automatic handover at 23:06 (`handover-starts.log` starts there, with `cf76be13` at 40%);
  its Claude Code compacted at its own default point for the 400K window (367,490 tokens,
  `trigger: auto`, `precomputed: true`), which a process with `DISABLE_AUTO_COMPACT=1` does not do.
  So it was started before automatic handover was on and never had the variable; Switch watches
  only tabs it started with it (Claude Code reads it once, at start). Now such a tab says so once
  in its composer while the setting is on, with Dismiss (`auto_handover::unwatched`, tested). The
  same session is watched today (a line at 10:07 on 2026-12-02), in a process started since.
  Read only: the transcript and Switch's own log; nothing in the account was changed.

- **Ctrl+Shift+V pastes plain text in Chat** (owner, 2026-12-02; done on `round3`). In the message
  box Ctrl+Shift+V now pastes the clipboard's plain text, unconverted (as the context menu's
  "Paste as plain text"); a picture is Ctrl+V's when the clipboard holds only a picture, or
  Attach… → Paste picture. Decided: plain paste is text only, so with only a picture on the
  clipboard it attaches nothing and the box says where pictures are pasted from (the context
  menu's entry used to fall through to the picture); the context menu now shows Ctrl+V and
  Ctrl+Shift+V. Tests: the text as copied, a picture-only clipboard, Ctrl+V's picture. Not seen in
  the running app; the key route itself (Ctrl+Shift+V reaching the plain paste) is not under test
  (it reads the real clipboard).

- **A new session's model chip read "Model ▾"** (owner's screenshot, 2026-12-02: the header over
  the new chat read "Opus 5.5 with medium effort"; done on `round3`). The chip now names, in this
  order: a `/model` reported since, the transcript's model, the model Claude Code's banner names
  (the header itself; read once from the screen after the frame while nothing else names one, never
  on a key), then the launch's model (`effort::starting_model`: `--model`, the account's
  `ANTHROPIC_MODEL`, `model` in the local, project and account settings; for a JSON tab, which has
  no banner). Decided: the banner before the launch's model, since it is exactly what the header
  shows (an alias such as `opus` would otherwise read "Opus" without its version); "Model ▾" only
  when none of them says anything. Composer change is one line (`Chat::chip_model`). Tests: the
  order of the four, the starting model's sources. Not seen in the running app.
  Review fix (2026-12-02): the banner's model is kept with the transcript generation it was read
  in and read again in a new one, and the launch's model is not used once a model was reported
  or named (after `/model`, a turn and `/clear` the chip showed the old banner's model). Test.

- **A goal set while a turn runs never reached the agent** (owner, 2026-12-02, screenshot: chip
  "Goal · 0 of 5", "waiting for background tasks to report"; done on `round3`). The goal's first
  message (`Goal::first_due`, ended by `Goal::sent`) now goes once at the first turn end after it
  was set, even while shells, agents, MCP tasks, workflows or the watcher's process check hold:
  in the goal's rules, in `goal_send` and in the echo stage (`GoalPaste::first`; a shell that
  starts between paste and echo still interrupts it). Everything else still holds it (a turn on
  the screen, a card, a draft, a send on its way, terminal keys, a subagent's view, the first
  reading of a long transcript). Decided: a goal read back after a restart, or carried by a
  handover whose document named it, counts as told; an edit keeps what the goal before it had;
  Resume does not make a first message due again. Tests: core (the first message through
  shells, agents and tasks, the gate still holding it, once only, the next one waiting and
  pausing; who has been told), the window over recorded screens (paste, echo and Enter with a
  shell running; the owner's case of a goal set during a turn with an MCP task), and a JSON tab
  (one message at the turn's end, never into the turn, never twice). Not seen in the running app.

- **A message from the user no longer pauses the goal** (owner, 2026-12-02: "don't pause goal when I
  write something"; done on `round3`). `Paused::User` is now Stop and Pause only. A message of the
  user's (`Goal::heard`, each counted once) leaves a running or waiting goal running with its
  count in a row at nought; a message recorded after a BLOCKED turn ended is the answer and takes
  the goal up again as Resume does; any other pause still needs Resume. Found while building it:
  without the pause, a message typed into the reminder's turn (or a second copy of its words)
  would have let that turn's MET count; a user's prompt at or after the reminder now takes the
  turn's status away. Send in Chat no longer pauses; Stop in a JSON tab now pauses too (it did
  not). Decided: a blocked goal is read only while its tab is polled for other reasons (the tab
  shown), not kept awake for an answer; a goal carried through a handover while blocked still
  needs Resume. Tests: core (running, waiting, blocked, other pauses, the status taken away), the
  window over recorded screens (a message, Stop, Resume, a blocked goal answered), Stop in a JSON
  tab. Not seen in the running app.
  Review fixes (2026-12-02): the look that takes a blocked goal up again sends nothing (its facts
  were read for a goal that sends nothing), and the send asks the whole hold again (`goal_hold`:
  window, drawer focus, handover or compact job, rollover, full context); a message Chat queued
  into the BLOCKED turn and Claude Code released after it is not the answer (`queued::Entered`,
  terminal and JSON tabs); a message after the reminder's turn ended no longer takes its status
  away; a `!` prompt is no message; a reminder in a rewritten transcript forgets what was heard.
  Tests for each. Second review: each entered message pairs with exactly one prompt (the same
  words typed again at rest after BLOCKED are the answer), and unpaired entries are kept until
  paired instead of the last eight. Tests for both. Third review: entries are keyed by session
  and generation and forgotten when the tab follows another session (`/clear`, a handover's
  `/clear`, a JSON reset), nothing is paired while a subagent's view is open, a put-back text
  with attachment paths still finds its entry, pairing is incremental and compares last words
  first, and the unpaired bound is 32 with the dropped one's prompt read as queued. Tests for
  each.

- **The compatibility check on the owner's subscription** (owner, 2026-12-02, done on `round3`).
  The `ANTHROPIC_API_KEY` secret's account had only promotional credit, which Claude Code cannot
  spend; the repository now also has `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token`). Done:
  `recorder compat --oauth-token-env NAME` uses the token when that variable holds one and falls
  back to `--api-key-env` otherwise; the token goes to `claude` as `CLAUDE_CODE_OAUTH_TOKEN` in a
  scratch config folder with `hasCompletedOnboarding` (no login or first-run screen) and without
  any `ANTHROPIC_*` variable; the workflow gives both recording steps (screens and JSON mode) the
  token, and the key only when there is no token; cargo and the check never see either; `REC_ENV`
  no longer reaches `claude`; the recorder scrubs any copy of the secret from what it writes
  (`[secret]`). The workflow says the token is tied to the owner's subscription. Tests: the choice
  and fallback, the scratch config, the removals, the scrub, the workflow's steps. Checked by hand
  with a dummy token on 2.1.333: Claude Code starts to the input box with no sign-in screen, and
  `claude auth status` says `oauth_token` with the token alone but `api_key` when a key is beside
  it. Never run in Actions with the real token (that needs a push to main and a run).
  Review fixes (2026-12-02): a workflow step "Take the secrets out of the recordings" runs
  `recorder scrub <out>` however the run ended (a time limit, a cancel, a crash), before the
  upload, which goes only when it worked; the scrub replaces every run of 12 or more characters
  of a secret, so a token wrapped over two rows or cut by an escape sequence is caught (at most
  11 characters stay per piece); no helper process (the `mklink` shell, `claude --version`,
  PowerShell) gets a secret variable or `REC_ENV`. Tests: the step's place and condition, runs
  across a wrap and an escape, the helpers' environment; `recorder scrub` run by hand on a
  scratch folder.
  Second review: the scrub counts what it could not list, read or write, and any link or
  junction, and `recorder scrub` exits 1 on any (no upload, no issue: the issue step waits for
  the scrub too); `taskkill` gets no secret. Tests: a file held without sharing, a junction, a
  missing folder; the binary run by hand on a junction (exit 1).

- **Update Claude Code only to versions the compatibility check passed, at Switch's start**
  (owner, 2026-12-02, with its agreed design; done 2026-12-02 on `startup-update`, docs/DESIGN.md
  "Claude Code updates at the start"). The check's job `publish` adds a version that passed whole
  (`ok`) to `claude-code-ok.txt`, an asset of the newest release (beside `hub.txt`, read without
  credentials at `.../releases/latest/download/`); the release workflow carries it on to each new
  release; a mismatch, error, skip or partial run publishes nothing. At the start the lookup (5 s,
  only the lookup; an answer from the last three hours and the installed version of an unchanged
  `claude.exe` are reused) runs while the sessions are read; until it ends the tabs, Reopen and New
  session wait (queued, carried out after, tabs first) under a bar with the seconds left; a newer
  passed version, while no `claude.exe` of the native install runs, is installed with `claude
  install <version>` in a progress window with "Skip this time", checked with `claude --version`;
  then the tabs open and a notice names the version. Never a downgrade; any failure opens the tabs
  on the installed version and says why once. Settings › Claude Code › Updates: the switch (on by
  default) and one base address for both files (https or a folder; saved by Save, read at the next
  start). Switch has no updater of its own, so its step is a seam (`switch_update_first`). Decided
  here: the file's place and grammar (`claude-code-ok: 1`, `ok:` lines, newest 20), https only
  (plain http refused by the toolkit's download; mirror to a folder instead), no lookup in a second
  window, "Skip" ends the installer process (a cut install is redone at the next start), a
  `claude.exe` whose file cannot be read counts as running. Tested: the step's script in PowerShell
  with a stand-in `gh` (recorder tests), the writer script in PowerShell 5.1 and 7, the lookup, the
  queue, the install, Skip, a failing installer, no network, a timeout, Claude Code running, never a
  downgrade, against a stand-in `claude.cmd` and a list in a folder or a stand-in transport. Not
  seen: a real run of the workflow (the API account has no credit; nothing is published until a run
  passes), the start-up in the running app against GitHub, a real `claude install` (never run while
  building, by the owner's rule), the progress window and the bar on screen. Left: whether
  `claude install` prints progress worth showing (the window shows its last line).
  After review (2026-12-02, same branch): a remembered list never installs by itself (the address
  is asked again first; failing that, nothing is installed); the installer runs in a job object
  (started suspended) and Skip ends the whole job, offered only until the program's file changes;
  the running check is made again right before the installer starts; output pipes are no longer
  waited for (a process left behind, or one started at the same moment, could hold them); the
  native install is told by file identity and canonical path, a `claude.exe` first on the PATH that
  is not it is never updated (said once). Second review (2026-12-02, coordinator's decision: no
  automatic repair): Switch never replaces `~/.local/bin/claude.exe` by itself; only a missing
  program gets a notice with "Put back Claude Code <v>" (a kept version the list read now names as
  passed, never a withdrawn one) and the reinstall command; a program that does not answer is only
  said once, nothing changed; `~/.local/bin` off the PATH is read directly; the lookup's 5 s cover
  only the lookup, and a given-up lookup writes nothing; the running check is off the window's
  thread; a version can be withdrawn. Third review (2026-12-02, coordinator: withdrawal must not
  depend on downloads): the withdrawals live in `tools/claude-code-withdrawn.txt` (a commit to it
  withdraws; `claude-code-withdrawn.yml` publishes again on its push), every publish reads it from
  the checkout through `tools/publish-claude-code-ok.ps1` and fails on a listed list it cannot
  download; a list in which nothing counts is valid; one grammar for Switch, the writer and the
  mirror, with shared vectors (`tools/claude-code-ok-grammar.txt`); a New session asked for during the check waits for the
  tabs and anything over the window; the update's notices queue instead of replacing one another;
  publishing joins the lists of the five releases before the newest (a release made meanwhile has
  none yet). Each with a test (the job kill with a stand-in that leaves a process of its own).
- **Claude Code updated itself although the owner had switched updates off** (2026-12-02; done
  2026-12-02 on `startup-update`). Each tab's tip names the Claude Code version its process runs
  (read once per process from `sessions/<pid>.json`'s `version`), Settings › Claude Code › Updates
  lists the versions the open tabs run, and a tab on a version newer than the newest checked one is
  said once per version. "Claude Code updates off" in the same page writes only `env.DISABLE_AUTOUPDATER`
  (`"1"`) to the master and to each account with settings of its own, under the settings sync's
  turn and lock, each replaced file backed up, a file that already says it left untouched (the
  owner's own `"1"` stays byte for byte); the sync after shares the master's file. Checked by tests:
  `autoUpdatesChannel` taken out of the files does not come back, whether taken out in one account
  that is not the master or in every file by hand (the master's file wins, which has none); Switch
  never writes that key. Not seen in the running app.

- **A new tab whose terminal is taken as ended while its process lives** (reported after 0.1.11,
  session `af386738`; done in part 2026-12-02 on `fixes-0112`). Not reproduced, and the cause was
  not found: the toolkit's pty reports an end only from its wait on the process handle, so a
  terminal "ended" with its process alive was not seen to happen here; another cause (no live
  record matched: account, folder or process differing) fits the evidence as well. Done:
  `identify_tabs` no longer skips a Claude tab whose terminal ended while its process is still a
  running Claude Code in the process list. Such a tab is identified from its live record
  (`Tab::lost`), so Chat shows its conversation and the saved tabs keep it. The window says once
  that the process still runs and what to do (close the tab and reopen the session; the old console
  cannot be attached again). A Claude tab with no session a minute after it started writes one line
  to `tab-identity.log` beside config.json with what was compared (the process's parent and image,
  account, folder, and each running record), so the next report shows why. Tests: the lost tab
  stays in the saves past the minute an ended tab is kept; the process check (a reused id of
  another program does not count); the log line's content. Not seen in the running app. Left: the
  cause, from the log once it happens again.
  Review fix (2026-12-02): a lost tab was tried once, so a record that came later never identified
  it while the notice said it was kept. Now it is identified at every poll until it is (the poll
  runs while such a tab is there, `Tab::lost_unsettled`), the notice says "kept" only when the
  session is known (else that it is not saved yet, and again once found), the log line is written
  at once for it, the process must have started within a minute of the tab (`win::started`), and
  `lost` is cleared when the process is gone. Test with a real `cmd.exe` pty whose terminal is
  marked ended: not known, then identified and kept when its record comes, said once, let go
  after it is killed.

- **A URL copied from Chrome's address bar pasted as a Markdown link with the page title** (owner,
  2026-12-02; done 2026-12-02 on `round4`). Chrome puts `<a href>title</a>` in the HTML and the
  bare address in the text, and the rich paste converted the HTML. Done: when the clipboard's plain
  text is one address alone (`scheme://…` or `mailto:…`, trimmed, one line), it is pasted as
  copied and the HTML is not read (`rich_paste::pasted`). Tests: Chrome-shaped CF_HTML (header,
  offsets, page around the fragment) for the address bar gives the address, also with a line end
  and a long query; a link inside more text is still converted; what counts as one address. Not
  seen in the running app (no paste from a real Chrome).

- **The user's own messages were not rendered as Markdown** (owner, 2026-12-02, "the look", with
  the item above; done 2026-12-02 on `round4` for web links, inline code and fenced code).
  A sent message with only those marks is drawn in Chat by the answers' renderer
  (`Preview::sent`) on the bubble's colour, its typed line ends kept, the bubble as wide as its
  widest line and ending at its last line. Only the drawing changed: the row's `raw` and every
  transcript item keep the sent text, so Copy, Branch, Rewind, recall, the queue's matching, the
  send's echo checks and goal reminders are untouched; nothing runs on a keystroke (rows are shaped
  when the conversation is laid out, and kept while their text and width do not change). Plain
  text, a message with an HTML-like `<T>`, Session view and messages over 64 KB are drawn as
  before. Tests: a pixel test in dark and light (the bubble's colour to its edges, the link in the
  accent colour, as tall as a plain one-line bubble, Copy gives the sent text, a fenced block's
  Copy has the code); width and height at scale 1 and 1.5; line ends kept outside fences only;
  which messages are rendered. Looked at by eye in the test's pictures (`CS_SHOT_DIR`). Not seen in
  the running app. Left: a path to a non-Markdown file (a `.png`, a `.pdf`) in a rendered message
  is not a link as it is in a plain bubble (the answers' renderer links only Markdown files and web
  addresses); headings, lists and quotes alone are left as typed on purpose.
  Review fixes (2026-12-02): rendering could lose or change what was typed (a link definition
  line vanished, an escape ate the backslash of `\.claude` or `\\server`, `&lt;` balanced a hidden
  `<T>`, `&amp;`, `&copy;` and `:smile:` were decoded, `2*3*4` showed `234`), and a selection
  copies what is shown. Now the shown text is compared, in order, with the typed text with only
  the renderer's marks taken out (`preview::faithful`); any other difference, a link to anything
  but an accepted web address, or unsupported Markdown draws the whole message as typed. The
  parsed blocks and spans are checked first so lists, rules and emphasis cannot hide path or glob
  characters. Tests cover these fallbacks, the supported links and code, and copying the sent text.
  A link in a message of the user's shows its address in a tooltip when the pointer rests on it
  (`Target::SentLink`); tested at the conversation (the address over the link, nothing over the
  rest or a message with no link); the tooltip itself not seen drawn. The queued bubble stays a
  one-line preview, not rendered (DESIGN, Queued messages: why).

- **The test `a_lost_terminal_is_identified_when_its_record_comes_and_let_go_when_its_process_ends`
  failed about one run in four** (done 2026-12-02 on `round4`). Not a race in the app: the test's
  stand-in process ended by itself. It started `%SystemRoot%\System32/cmd.exe`, and cmd.exe reads
  the `/` in its own path as a switch, prints "The syntax of the command is incorrect." and exits
  with code 1 within milliseconds (seen in its output, and its exit code read from the process).
  The test passed only when both polls ran before that exit; under load (parallel tests) the second
  poll came after it, the app rightly let the tab go, and the session id was never applied. With a
  pause of 300 ms between the polls it failed 32 of 32 runs. Fixed by joining the path part by
  part (and the same in `termapp`'s test stand-in for Claude Code, built the same way and meant
  to run `exit 0`). Checked: with a 1.5 s pause between the polls, 24 of 24 runs passed with 8 at
  once; without it, 32 of 32 with 8 at once (3 of 32 had failed before); 20 runs alone; three full
  workspace runs.

- **Handover thresholds: "make it simple", soft and hard points, a quiet spell** (reported after
  0.1.11, session `e3b10474`; done 2026-12-02 on `fixes-0112`). The percentage now counts from the
  model's whole context (`model_window`: 1M for Opus 5.5, 200K for older models), not from Claude
  Code's `autoCompactWindow`; with none set, Claude Code's own point as before. Settings ›
  Handovers: **Roll over at (of context)** (the hard point, the owner's existing `compact.auto.percent`, at the
  next turn end, with the tokens shown for Opus 5.5 and Sonnet 4.6), **Earlier, when quiet,
  from** (the soft point, new, off by default), **Quiet means** (the quiet spell, new, 3 minutes)
  and **Claude Code would compact** (read only, from the current account's settings). Quiet: the
  turn ended, no key typed in the window and nothing written to the transcript for the spell;
  the watcher reads the tail again each poll while it waits. The start log and the notices name
  the scale ("40% of Opus 5.5's 1M = 400K"). Background work still holds every automatic start.
  Decided: the owner's 40 and `fixed` are kept as they are; 40 is the hard point and now lands at
  400K on Opus 5.5 (was 160K) and 80K on a 200K model; a window started with it set is told once
  (an info bar, `compact.auto.scaleTold`); the soft point stays off until chosen, since the
  owner's proposed 60 % was on the old scale and above the hard point. Not done: raising an
  account's `autoCompactWindow` to 1M where Claude Code would compact first. Switch's watched tabs
  run with `DISABLE_AUTO_COMPACT=1`, so Claude Code cannot compact first in them. Writing the
  accounts' `settings.json` was also out of bounds for this work. The page says where Claude
  Code's point is and that it matters only in other tabs. Tests: the soft point in
  `rollover::decide` (quiet or not, running turn, past the hard point, agent mode); the
  preferences round trip with an old file (no soft point, 3 minutes, not told); the scale
  (`the_percentage_counts_from_the_models_whole_context`, the owner's 40 % due at 400K and not
  at 160K); the quiet check and the re-read; the one-time notice keeping 40 and `fixed`; the log
  line. Not seen in the running app; the page was not looked at (no demo flag opens it).
  Review fix (2026-12-02): the scale notice was shown to anyone with a percentage; a percentage
  chosen in Settings now marks it told, so only one an older version saved is explained (tested
  with a real config file).
  Review fix (2026-12-02): the whole window ignored a configured compaction window, so a `[1m]`
  session whose transcript omits the opt-in (Sonnet 4.6 with a 400K `autoCompactWindow`) counted
  from 200K (80K at 40 %). A configured window above 200K now counts as a long context, the same
  evidence `window()` takes (1M, 400K at 40 %); not with 1M context turned off. Tested. The
  toolkit-compaction question (session `eb8eeca8`) did not fall out of this and stays open.

- **The session list's account dot always shows** (reported after 0.1.11; done 2026-12-02 on
  `fixes-0112`). The dot is the tab's account, else the running record's, else the last verified
  launch or owner in `history.json` (`launch::last_accounts`, all sessions at once, read again
  only when the file's stamp changes, so no read per row), else the Desktop index; none, no dot.
  Decided: running is a ring in the dot's colour around it (the state line still says Running or
  Waiting for you); "the marks" named in the report hold no account, so they are not a source.
  Tests: `every_sessions_last_account_is_read_at_once_as_one_by_one` (core) and
  `a_stopped_sessions_dot_is_the_account_it_last_ran_as`. Review fix (2026-12-02): the history is
  read again when the accounts change too, and neither it nor the Desktop index names an account
  that is gone (tested). Looked at in the demo's list
  (release build: every row has its dot, the running and the waiting session a ring); not with the
  owner's sessions.

- **Chat's message time shows and hides with Copy and Branch** (reported after 0.1.11; done
  2026-12-02 on `fixes-0112`). `ui/paint.rs` draws the time under the same condition as the
  buttons (pointer over the message or its footer, or the newest answer); its room is kept while
  hidden, so nothing moves. Decided: a message with a time and no buttons follows the same rule.
  DESIGN updated. Test: `a_messages_time_shows_and_hides_with_its_buttons` (the pixels left of a
  prompt's Copy have ink while it is pointed at and none away from it; fails on the old drawing).
  Not seen in the running app.

- **Workflow rows sorted in with the agents** (reported after 0.1.11; done 2026-12-02 on
  `fixes-0112`). The Agents page and Chat's Details list the running and waiting agents' cards,
  then the running workflow runs, then the finished agents, then the other runs (Completed, Failed,
  Stopped, Unknown), each group in its old order; the "Workflows" heading is gone. Decided: a run
  whose state is Unknown (its Claude Code is gone) goes with the finished, as its agents show `?`.
  Test: `running_runs_sort_in_with_the_running_agents_and_ended_ones_with_the_ended` (the rows'
  places on a drawn page). Not seen in the running app; the README pictures (`12-workflows-*`)
  were not drawn again.

- **A handover stole focus** (reported after 0.1.11; done 2026-12-02 on `fixes-0112`). Both
  `Msg::Handover` and `Msg::HandoverNotice` came only from the handover channel, that is from
  another process (`/switch-compact`, `compact --open`, the automatic handover's agent), and both
  called `tray::show` (unminimize and `focus_window`). Decided: everything from the channel counts
  as a background handover, also `compact --open` typed in a terminal (the user is in that
  terminal, not in Switch). Now `external_handover_attention`: nothing more when the window is in
  front (the info bar shows it), else `tray::flash`, and a tray notice too when the window is hidden
  in the tray; never unminimized or focused. A handover started from Switch's own window (the
  dialog, the Handover chip, the automatic handover in a tab) never went through this path and is
  unchanged. Not unit-tested (window calls only); not seen in the running app.

- **A running workflow disappeared from the Agents page** (reported after 0.1.11, session
  `43f3e04a`, run s46; done 2026-12-02 on `fixes-0112`). Cause as reported: rows were built only
  from launch records in the loaded 256 KB tail. Decided: rather than rows from run folders alone
  (a folder has no task id, so its end notice could not be matched, nor whether it still runs),
  the reader streams the history before its tail once when it opens a transcript, for background
  work only (`Reader::scan_head`, at most the newest 64 MB, records that can hold a call, result
  or notice parsed): launches, end notices, stops and SendMessages of workflows, agents, shells and
  MCP tasks are then known however old. Tests: a run launched 400 KB before the end, read from a
  256 KB tail, keeps its row, running, with its folder read; its end notice that far back ends it;
  paging the history in gives the same single run; an ordinary agent's finished notice before the
  tail ends it (before, its own file read as waiting). Both fail without the scan. Checked
  read-only on the reported session (11 MB, still growing): s47 running and the three s46 runs
  listed (s46-class-points-round2 has finished since the report), open in 230 to 290 ms on the
  reader's thread instead of 165 ms; a 167 MB session opens in 270 to 285 ms (scan capped). Not
  seen in the running app. Left: a launch further back than 64 MB has no row.
  Review fix (2026-12-02): shells found by the scan that an earlier Claude Code started and never
  ended showed as running (count, rows, a redraw every poll). Verified: MCP tasks, workflow runs
  and agents already applied the parent-start rule (`mcp_running`, `workflow_running`,
  `agent_status`), shells did not. Now `Model::shell_running` applies it to the shell count, rows,
  Follow/Stop, tail reads and the goal's `live_shells`. The scan also runs after a reset, and the
  model's worker shows the tail first (`open_tail_first`) and sends the scan's result after it.
  Tests: the tail first, then the run; a replaced file scanned again; an old shell not counted, not
  stoppable and not followed.

- **The "sprawl" agent revived by SendMessage showed Finished** (second case of the report
  "A running workflow disappears from the Agents page", done 2026-12-02 on `fixes-0112`).
  `Background::agent_end` now drops a notification that a SendMessage to the agent (by id or
  launch name) follows, and `Background::agent_revived` makes the agent's sidecar `finished` and
  old final answer count no more once its own file has taken the message up; its next
  notification ends it again. Tests (`waiting_tests.rs`): a finished notice, a SendMessage, the
  agent's file growing after it (Running, sidecar still `finished`), the next notice (Finished);
  and a message sent before the notice changes nothing. Evidence and the replay are as reported
  (session `0967bd6a`, agent `ae99c9e29c1b3e4f1`); the fix was not replayed over those files (not
  in this worktree) nor seen in the running app. Review fix (2026-12-02): a message by name
  reached every agent ever launched with that name, so a failed agent whose name a later one took
  over was revived by the later one's messages; it now reaches the newest agent launched with the
  name before it (revivals and undone stops alike). Tested both ways.

- **Typing latency** (reported after 0.1.11, owner's top priority, done 2026-12-02 on
  `fixes-0112`). Measured first with a trace added for it (`CLAUDE_SWITCH_KEYTRACE=<file>`,
  `keytrace.rs`: each key's time from arrival to the end of its frame, its handler, the frame, and
  for a terminal key the frame of its echo) and `tools/keybench.ps1` (posts key messages to one
  Switch window, optionally with every core busy). What a key ran before its frame: the saved tabs'
  checkpoint (since 0.1.10, `431765c`: a key in the message box changed the draft, so every key
  encoded, wrote and flushed `terminal-tabs.json` twice and renamed it on the window thread; release,
  this PC: 7.3 ms median, 13.3 ms p90, 20.7 ms max idle, 70 ms max seen with all cores busy), the
  whole session tick (Chat's gate over the screen, 1.1 to 1.3 ms per Claude tab in release over
  recorded screens; more with cards), the attention and usage checks, then a frame of the whole
  window; terminal output that echoed a key ran the tick with a transcript poll before drawing its
  rows. Now (`typing.rs`): a key does its input work and draws, nothing else; the checkpoint only
  when the key opened, closed or moved a tab (text is saved by the timed check 1.5 s later, on its
  thread: a crash loses at most that much typing); the tick, attention and usage checks run at a
  wake right after the frame, at most every 100 ms while keys keep coming; a key sent to a terminal
  draws only the terminal's region; terminal output draws first and ticks after. Numbers (release,
  `--demo`, window 1600x1000, 200 keys at 50 ms twice, "load" = 28 busy processes on 28 logical
  cores, CPU at 100 %), before → after on the same binary:
  - Composer (demo Chat tab): handler 1.32 → 0.02 ms idle, 2.25 → 0.03 ms under load; key to frame
    median 4.3 → 3.1 ms idle, 7.1 → 4.9 ms under load; max under load 58 → 12 ms. The demo has no
    saved tabs, so its "before" leaves out the checkpoint above, which a real window paid on top.
  - Terminal (`--demo --shell cmd`, a real pty): key to echo frame median 5.1 → 3.6 ms idle,
    7.3 → 6.3 ms under load, p99 46 → 9 ms and max 91 → 15 ms under load; the key's own frame
    3.1 → 2.1 ms (the terminal's region only).
  Not measured: a real window with Claude tabs (the owner's case; a measuring run with the owner's
  data would have needed a second Switch on the owner's accounts). The frame was then the whole
  cost of a composer key (3 to 6 ms, the whole window repainted); done since (below, "Composer-only
  repaint"). Not seen in the running app with real tabs.
- **Composer-only repaint** (owner, 2026-12-02: "a key does only input work"; done 2026-12-02 on
  `ultracode`). A key that types, deletes or moves the caret or selection in Chat's message box
  asks for its text field only (`typing::KeyFrame::Field`), and the frame draws that field alone on
  the box's ground (`draw_chat_field`) when the window is as the last whole frame left it but for
  the text (no overlay, no other damage, the same rows, no command or file list, the same notice,
  Send look, shell mode and attachments); else the whole window, as before. Numbers (release,
  `--demo`, window 1600x1000, `tools/keybench.ps1` 200 letters and 200 Backspaces at 50 ms, twice
  each; "load" = 28 busy jobs on 28 logical cores), before → after, both binaries built from this
  branch: key to frame median 4.42/4.27 → 0.15/0.13 ms idle, p99 5.41/4.81 → 0.47/0.71 ms, max
  6.55/6.81 → 1.63/2.02 ms; under load median 4.98/4.93 → 0.27/0.28 ms, p99 7.18/6.04 →
  0.67/0.61 ms, max 9.45/7.55 → 5.56/2.81 ms; the frame itself median 4.32 → 0.08 ms idle and
  4.87 → 0.12 ms under load. The handler stays at 0.01 to 0.03 ms. The slow keys left are the
  ones that change more than the field (the first character arms Send, the last Backspace empties
  the box), drawn whole. Tested: a field-only frame drawn over a whole frame matches a fresh whole
  frame pixel for pixel in both themes, and an emptied box and a new row are drawn whole. Not seen
  in the running app with real Claude tabs (the demo's Chat tab only, through the bench).

- Toolkit adoption, second batch (2026-12-01, branch `toolkit/adopt-mid`): the details facts use `propgrid` and the composer notice uses `InfoBar` with `action_with` kinds (`docs/toolkit-suggestions-2026-12.md`). Left: selecting and copying values in the details grid (the grid is built each frame; its selection state would have to live in `AppState`), and the InfoBar's pressed look is not wired. Seen only in picture tests (`notice`, `notice-wake`, `notice-unsaved`, the details shot).

- The Sessions details show the conversation with the shared view, read-only, in a region that
  scrolls on its own (2026-11-28, branch `feature/workers-tab`; DESIGN.md, "Session organization").
  Seen in the picture test `sessions_details_shots` in both themes; not tried in the running app
  with a real, long transcript.
- Open a copy is in the palette and under "Open elsewhere"; the Desktop and cold-cache warnings
  share one confirmation. Both are documented in `DESIGN.md`.
- Shell and Desktop launches strip the CLI config, login and session variables. Confirm dialogs use
  Enter for the primary action and Escape to cancel.
- Ended tabs show their launch label with " (ended)"; terminal drag requests a redraw only when
  the selection changes. `app.rs` is under 600 lines again.
- New session asks for a folder and account. The running-session scan includes the last removed
  account's folder.
- The two CLI login records have the same account UUID. The Accounts dialog reads them separately
  and does not invoke `claude auth status`; no status-routing change was needed.

- **Update follow-ups** (done 2026-12-04 on `fu-updates`). JSON gate: the remembered list carries
  its address, is read again when the address is saved or reset and once before a version is
  refused; `real.rs` accepts any valid version; JSON-MODE.md says the list has no age limit with
  updates off and no longer calls `caps.rs` the only version-dependent code (test
  `json_reads_the_remembered_list_again_before_refusing…`). Installer: each held thread is
  confirmed stopped with `GetThreadContext` before the stamp is read, and a failed
  `AssignProcessToJobObject` drops the job (test `a_frozen_installer_is_in_its_job…`). List
  grammar: Switch, the writer and the mirror trim spaces and tabs only (vectors for NBSP, `\v` and
  tabs), CI runs the writer and mirror vectors, the mirror's loop reads CRLF vectors (tested).
  Self-update: an automatic app check's failure goes to the Settings row, a folder address is not
  checked automatically, the restart waits for a Compact dialog's job, `MajorVersion` and
  `MinorVersion` follow `DisplayVersion`, DESIGN.md says the release's notices asset counts and when
  the Claude Code lookup starts; tests: the queued New session opens after a failed start check,
  `switch_restart_allowed`, the split-tab test back on the normal restore with its own after-update
  test. `child.rs`'s flood test waits for the flood's end.
- (found fixed on 2026-12-06 cleanup; commit 665c6aa (Merge fix/review-scan, F34)) Done (review F34): a goal's first scan (4 ms slices on the window thread) no longer counts toward the ten-minute background wait; the slice size is unchanged.
- (found fixed on 2026-12-06 cleanup; commit c80ea25) Done (c80ea25): `goal_tick` ran per frame and `auto_handover_reached` read and parsed the
  account's `settings.json` on the UI thread. The goals are now looked at once a second (`goal_next`;
  on every tick only while a reminder or a cleared goal's notice is on its way, at once after a goal
  is set, cleared, paused or carried), and the account's settings are read again only when the
  file's write time or length changed or 2 s after the last read (`file_cache`). Reading the
  limits: 41 µs, cached 15 µs (debug).
- (found fixed on 2026-12-06 cleanup; commit c80ea25) Done (c80ea25): `sync_usage_setting` read the app's settings file every frame and event (and the
  tray's sync on every event). Same cache: 211 µs per read, 16 µs cached (debug).
- (found fixed on 2026-12-06 cleanup; commit e911309) Done (e911309): a title change (Claude Code's spinner) rebuilt the session list while it showed;
  now only a tab's end does (the list shows what runs, not titles), so no rate limit was needed.
  `pump_terms` no longer hashes the screen (120 µs per burst on 100 x 40, debug) nor scans it for a
  permission prompt when the output changed no row. Output that changes rows is still hashed.
- (found fixed on 2026-12-06 cleanup; commit 28d2bfc) Done (28d2bfc): the shown tab's transcript poll re-read every subagent's `.meta.json`; each is now
  read again only when its length or write time changed (always while written in the last 2 s).
  The folder listing and each agent's tail check stay.
- (found fixed on 2026-12-06 cleanup; merge 48d8815 (Copy as Markdown, list continuation)) **One Copy for a message, and it gives Markdown** — done. Selection Copy stays plain text.
- (found fixed on 2026-12-06 cleanup; merge 48d8815 (Copy as Markdown, list continuation)) **Shift+Enter continues a list in Chat's input** — done. Fenced code and year-like numbers are left alone.
- (found fixed on 2026-12-06 cleanup; every sub-item marked Done: 5ae4e1f, 149cbb2, 31d2ff0, 7451b25 (htmd paste), toolkit pin 4969c96) **From the owner's notes (2026-12-01; pictures in the owner's mdedit library,
  `apps/claude-switch-image-1..4.png`):**
  - Done (toolkit fix 829d66b, pin 4969c96; not seen on a real screen): Transparent terminal: text that Claude Code draws with its own background colour (the dim
    grey lines such as "Shell cwd was reset…" and "Allowed by auto mode", the submitted-prompt
    band) shows as a boxed, opaque block over the see-through background. Such backgrounds
    should blend with the transparency (or be drawn as the default background) instead.
    Cause (2026-12-01): the toolkit's `termview::backdrop::BackgroundOpacity::for_ink` raises a
    cell's opacity until its ink keeps 4.5:1 against any desktop; dim grey ink cannot at the
    requested opacity, so its cells go nearly opaque, one box per run of grey text. A toolkit
    change (then a new pin and its audit): raise the opacity of the whole screen evenly, or keep
    the requested opacity and lift the ink's lightness instead, so no single run stands out.
  - Done (5ae4e1f, one badge on the tab's colour dot; not seen on a real screen): The colour dots in the window's top left (beside the session name) sit badly: the green and
    orange dots overlap the title area and are not aligned with each other or the text.
  - Done (5ae4e1f): A message's time in Chat (e.g. "22:34" under a reply) does not fade like the rest of the
    secondary text; it should take the same dim treatment as the buttons beside it.
  - Done (5ae4e1f, first line, at most 140 characters): The Background panel's agent cards show too much text: the whole last shell command (heredocs,
    scripts, paths) fills the card. Show one or two lines, cut, with the full text on demand.
  - Done (149cbb2): Session view: give Chat the same tabs as the terminal side (Conversation, Tasks, Agents,
    Shells, Files, Outputs) with count badges. Where the two differ, keep the better one: the
    terminal's Files view is plainer than Chat's (which has diffs), so match both to the better
    design and implementation.
  - Done (5ae4e1f): Windows notifications: the app label and the title both say "Claude Switch", and only the
    third line names the session. Put the session's name in the title and what happened in the
    body; the app label alone says Claude Switch.
  - Done (31d2ff0, MCP tasks under Agents with an Output button that opens the Workers tab): Workers tab: show MCP-task agents (OpenCode jobs) together with normal agents. OpenCode agents
    already give message output like normal agents, so they can share one list and one card.
  - Done (this branch, `htmd`; not tried with a live Word or browser copy): Rich text paste in Chat's message box (owner, 2026-12-01): pasting from a browser, Word or
    another app with formatting should keep its structure (headings, lists, bold, links, code,
    tables) as Markdown instead of flattening it to plain text. Read the clipboard's HTML format
    (`CF_HTML`) when present, convert it to Markdown, and fall back to plain text.
- (found fixed on 2026-12-06 cleanup; commit 98a6dbd "Wrap long lines in Chat's edit diffs", merge 478d3a5) **Done (this branch, wrap; the sideways-scroll toggle was left out as the owner said): Wrap long lines in Chat's edit diffs** (owner, 2026-11-28, screenshot of a Markdown table row cut
  at the right edge). The patch view of an edit (line numbers, +/- and the changed text) cuts lines
  that are wider than the column. Wrap them instead: continuation rows keep the +/- background, are
  indented under the text (not under the number), and carry no line number; a long word or URL breaks
  anywhere. Selecting and Copy still give the original lines. Optionally a toggle to scroll sideways
  instead, for code where wrapping hurts.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 1 of "Reported after 0.1.0": **A newly added third account keeps saying "Not signed in" under usage** although its sign-in tab
   ended with "Login successful" and the account's header line says "Signed in to the CLI". The text
   comes from `usage_ui.rs` `state` (`Error::NoFile | Error::NotLoggedIn`, or no reading with
   `signed_in == Some(false)`). To find out: whether the usage attempt made before the sign-in is kept
   and never retried when the sign-in tab ends, whether Refresh is disabled in that state (it looks
   greyed in the owner's screenshot), and whether the new selective credential reader (W06) refuses
   what a fresh login writes.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 2 of "Reported after 0.1.0": **"Open Desktop as this account" answers "The Claude desktop app was not found on this computer"**
   (`Refusal::NoDesktopApp` from `core/launch.rs` `desktop_exe()`), on a PC where the desktop app is
   installed and the first account shows "Desktop app used". To find out: where the installed app
   really is (per-user installer, Store/MSIX package) against what `desktop_exe()` looks for, and
   whether the native-executable rule of the review rounds narrowed the search.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 3 of "Reported after 0.1.0": **Settings should be split into proper categories** (a category list with one page each) instead
   of one long scrolling list.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 4 of "Reported after 0.1.0": Seen in the same screenshot, not reported: the "This week by app" rows (Claude Code, Chats,
   Cowork, Other) show no figures; the Refresh buttons are cut off at the dialog's right edge; the
   first account shows no Session row while the second does.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 5 of "Reported after 0.1.0": **Hovering over an open context menu also highlights the list row underneath it** (owner,
   2026-11-26; seen with the session list's menu over the Recent list). The pointer position should
   not reach the list's hover state while a menu, dialog or palette is open above it. Also in that
   screenshot: "Archive session…" is greyed while "Archive folder…" is not; check that this is the
   pinned/running rule and not a mistake.
   Update to 1 (owner, same day): after restarting the app the third account shows as signed in.
   So the credentials were fine and the reader accepts them: the fault is that the usage state from
   before the sign-in is kept, and is not read again when the sign-in tab ends (or on Refresh).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 6 of "Reported after 0.1.0": **The Chat view's scrollbar cannot be clicked or dragged** (owner, 2026-11-26): the conversation
   scrolls by wheel only.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 7 of "Reported after 0.1.0": **The Chat view's "/model" button only opens the terminal drawer; nothing happens there** (owner,
   2026-11-26). It should type the command into the terminal so the CLI shows its model menu. To find
   out: whether the send is now refused by one of the review rounds' vetoes (unverified pane identity,
   no fresh completed turn, bracketed paste state) and fails silently, where a typed "/" from the
   composer goes through the same path. A refusal must at least say why.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 8 of "Reported after 0.1.0": **Compact and handover should offer the agent for the new chat** (owner, 2026-11-26). When a
   handover is opened in a new chat (CLI or Desktop, this account or another), show a choice of
   agent to start it with: the default (plain Claude) and the agents the target account has
   (`~/.claude/agents/*.md`, the project's `.claude/agents/`, plugin agents), passed as
   `claude --agent <name>` for the CLI. To find out: what the Desktop app accepts for this (it may take
   none, in which case the choice is CLI-only and says so), and whether the choice belongs in the
   handover editor before opening or in the "Open as…" menu. The default stays plain Claude.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 9 of "Reported after 0.1.0": **After a new terminal opens, the mouse pointer sometimes stays a text caret everywhere** (owner,
   2026-11-26), also outside the terminal. Not reproduced yet. To find out: whether the terminal
   widget sets the text cursor on hover and the reset on leave is skipped when the tab is created
   under the pointer (no enter/leave pair), and whether the app or the toolkit owns the cursor
   choice each frame. Possibly related to the toolkit's cursor-shape item already noted there.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 10 of "Reported after 0.1.0": **Quick access to common slash commands in the Chat view, and CLI menus answered from the chat**
    (owner, 2026-11-26). Mock-ups: https://claude.ai/artifact/CVdwHaufYDmg86uvapfgYN (private to the
    owner). A: the hint line under the message box becomes chips (Model, Effort, Context, Compact,
    Clear, "/ …"); a chip with choices applies the choice directly (`/model sonnet`) and updates when
    the CLI confirms. B: typing "/" opens a list of built-in commands, the account's skills and plugins
    and the user's own, with pinned ones first and argument choices inline. C: a selection menu or
    permission question the CLI draws in the terminal is shown as a card of buttons; a tap sends the
    option's keys, and nothing is sent if the screen changed meanwhile. D: Settings > Chat > Quick
    commands (which chips, order, own commands, the switch for C). Replaces the single "/model" button
    (item 7). To find out: which commands take their argument on the line (`/model <name>` does;
    `/effort` to check), and how reliably the menus can be read from the terminal screen.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 11 of "Reported after 0.1.0": **A clipboard picture can never be sent from the Chat view, and the reason disappears** (owner,
    2026-11-26, with screenshots). Cause found: the second review (`706be9a`) made `chat_send` refuse
    every draft holding a `Chip::Clipboard` ("Open the terminal to attach and preview…") and open the
    drawer, so the picture paste the Chat view was built for cannot work. The refusal is in
    `chat.error`, which every keystroke clears (`chat_key`, `chat_text`), so the message and "Send
    anyway" vanish as soon as the user types; Send looks disabled with no reason shown. Also against
    the usual chat conventions: the picture is a text chip above the box instead of a thumbnail inside
    it, and a draft sent during a running turn is refused instead of queued (the CLI queues it
    itself). Proposed: send the picture as Alt+V, wait until the CLI's input line shows the
    `[Image #n]` marker, then paste the text and Enter (never both at once, as DESIGN.md asks); keep a
    refusal on screen until its cause changes; a thumbnail inside the box; queue during a turn.
    Picked (owner, same day): A (chips) and B (the "/" list). C and D are not decided.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 13 of "Reported after 0.1.0": **The Session view (the narrow side panel beside a terminal) gets the same conversation design**
    (owner, 2026-11-26, screenshot). Today it is the same grey cards as the Chat view, with tool calls
    as cards of their own ("Read …", "Bash …", "2 tool calls"). Apply artboard E at panel width: the
    user's messages tinted and right-aligned, Claude's answers without a card, tool calls as compact
    mono rows grouped under the answer, Markdown files opening in the viewer. Share the drawing code
    with the Chat view rather than keeping two looks; the panel keeps its own width and font size.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 15 of "Reported after 0.1.0": **The Details panel's Files list (and its Tasks and Agents rows) cannot be clicked** (owner,
    2026-11-26, screenshot): the rows have a ▸ but nothing expands or opens. A file row should open
    the file (Markdown in the viewer panel of item 12, other files with the system's default app,
    only files the transcript names), ▸ should expand its edits, and Tasks and Agents rows should
    expand to their detail.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 16 of "Reported after 0.1.0": **Show the CLI's live working line in the Chat view** (owner, 2026-11-26, screenshot of
    "✻ Shimmying… (53m 37s · ↓ 27.1k tokens)"). Today the Chat view reads that line only to tell
    that a turn is running (`view/chat/submission.rs`, "esc to interrupt"); it never shows it. Show it
    live at the foot of the conversation while a turn runs: the CLI's word, the elapsed time and the
    token count as the CLI prints them, updated as the terminal screen changes, with Stop beside it;
    gone when the turn ends. Read only from the visible screen rows; if the line cannot be parsed,
    show "Working…" with the elapsed time the app measures itself.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 17 of "Reported after 0.1.0": **Background shells stay hidden at the foot of the terminal** (owner, 2026-11-26, screenshot of
    "3 shells still running · ↓ to manage"). Proposed in artboard F of the mock-ups: a "Shells" tab in
    the Details panel with a count, one row per shell Claude started in the background (command,
    running time, status), a running row expands to its last output lines with Full output, Follow and
    Stop…; finished shells below with their exit code; a "3 shells running" chip under the message box
    opens the tab; tool rows of background commands carry a "background" mark. Source: the
    transcript's background Bash calls and the output files their results name (read-only, only files
    the transcript names). Stop asks first and goes through the CLI's own shell manager (the "↓ to
    manage" menu); the app never kills processes itself. Not approved yet.
    Approved (owner, same day): build F as drawn.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 18 of "Reported after 0.1.0": **Artifacts and other outputs reachable from the chat or the Details panel** (owner, 2026-11-26).
    Things a session produced outside the working folder should be one click away: claude.ai
    artifact links published in the session (from tool results and Claude's text), pull requests and
    other http(s) links Claude gave, pictures and files it saved. Proposed: an "Outputs" tab in the
    Details panel (beside Files) listing them newest first with their kind, title and time, each
    opening in the browser or the viewer; the same items as link cards under the answer that made
    them. Links open only as http(s) in the default browser, files under the same rules as item 12.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 19 of "Reported after 0.1.0": **Choose the new session's agent from the plugin and the command line** (owner, 2026-11-26).
    The plugin goes straight from the command to the new session, so the handover dialog's agent
    choice (item 8) is never shown, and `claude-switch compact` has no agent option. Add
    `--agent <name>` to `claude-switch compact` (same name rules and `--` placement as item 8), let the
    plugin take `agent:<name>` as the first word of its arguments (the rest stays literal focus text),
    and add a default agent in Settings › Handover used when none is named (default: none, plain
    Claude). Also found: the plugin called `claude-switch` from PATH, which the installer never sets;
    the plugin now falls back to the installed exe (commit 915ef71 on `integrate`); decide whether the
    installer should also offer to add itself to PATH.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 20 of "Reported after 0.1.0": **Up in the Chat composer should step back through earlier prompts, as in the CLI and Desktop**
    (owner, 2026-11-26: it does not). Code exists (`view/chat/input.rs`, `recall`) but only when the box
    is empty and only over prompts loaded from the transcript; find why it does not work for the
    owner (key routed elsewhere, the box not empty, history empty). Expected: Up on the first line
    (any text) steps to the previous prompt and keeps the unsent draft; Down past the newest brings
    the draft back; Escape leaves recall with the draft; prompts typed in the terminal count too;
    no duplicates in a row.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 21 of "Reported after 0.1.0": **A chat opened from a handover is named "Claude Switch handover"** (owner, 2026-11-26), every one
    of them. It should carry a name related to the session it came from, e.g. the source session's
    name (or its first prompt's summary) with " · continued" or a running number, editable in the
    handover dialog before opening. To find out: where the name comes from (the handover text's first
    heading becoming the session title, or the CLI's own naming), and whether the CLI takes a name on
    launch or the app should set it afterwards through Claude Switch's own session names.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 22 of "Reported after 0.1.0": **Later: Settings › Chat › Quick commands** (owner, 2026-11-26: "note D"), artboard D of the
    mock-ups: which chips show under the message box and in what order, the user's own commands with
    arguments, back to the defaults, and the switch for answering the CLI's menus from the chat
    (artboard C, not picked). **Done (2026-11-27):** a Chat page in Settings (after Sessions) with
    seven chip slots (dropdowns: a picked chip swaps, None hides), three own command lines as chips
    after the others (shown when they fit whole; a click runs the line with the direct-slash checks),
    Restore defaults, and "Answer menus from the chat" (off: no menu, picker, plan or permission card;
    questions keep theirs). Stored under `chat`; older files load the defaults, unknown chip keys and
    `chat` fields from newer versions are kept through merged saves. The mock-ups (artboards C and D)
    are not in the repository, so the page follows the existing Settings conventions instead of the
    drawing. Checked: unit tests for reading, merging, slot swaps, validation, the page, the toolbar
    order and fit, and the switch's gate. Not checked: a running app, a live Claude Code session, the
    owner's mock-up.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 23 of "Reported after 0.1.0": **Fresh chats refuse every send: "The terminal is showing a full-screen view"** (owner,
    2026-11-26, after 0.1.1). Likely cause, not yet confirmed on the owner's machine: Claude Code now
    starts new sessions in its fullscreen renderer (the `tui` setting, research preview; default for
    first use since 2026-05-06 / v2.1.239, per https://code.claude.com/docs/en/fullscreen.md), which
    draws in the terminal's alternate screen. The Chat view treats any alternate screen as a
    foreign full-screen program and vetoes sending (`view/chat/submission.rs`, `ALTERNATE`). Check
    first: `/tui` in such a session names the renderer. Options, not decided: (a) accept the
    alternate screen when the CLI's own input box and prompt are recognised there (the box is fixed
    at the bottom; footer and prompt rows to be captured from a real fullscreen session), keeping
    the veto for other full-screen programs; (b) start CLI tabs with
    `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` (classic renderer) as a setting; (c) both, with (b) as
    a fallback. On Windows the docs also suggest `CLAUDE_CODE_ALT_SCREEN_FULL_REPAINT=1` against
    stale text under ConPTY. Not started (owner: record first).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 24 of "Reported after 0.1.0": **A fresh chat refuses its first message: "The current session could not be verified"** (owner,
    2026-11-26, after switching that session to the classic renderer). Cause found in code, not yet
    seen live: a new session's tab is verified by matching the CLI's live session record to its
    transcript file (`view/mod.rs` `update_identity` → `view/model.rs` `discover`), and `discover`
    needs `<session-id>.jsonl` to exist; Claude Code writes that file only with the first prompt. So
    the Chat view refuses exactly the message that would create it: the first message of every new
    chat must be typed in the terminal. In fullscreen mode item 23's veto hid this. Fix direction, not
    decided: treat "live record names this tab's process and a valid new session ID, no transcript
    yet" as verified-for-the-first-send (pin that ID, then require the file to appear with it), keeping
    the refusal for a mismatching or missing record.
    Items 23 and 24: fix after the required toolkit pull requests are merged (owner, 2026-11-26).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 25 of "Reported after 0.1.0": **Automatic handover instead of Claude Code's own compaction, in Claude Switch's tabs only**
    (owner, 2026-11-26; decided):
    - Only for CLI tabs Claude Switch starts; nothing outside the app changes (no plugin hook, no
      global setting). Those tabs start the CLI with `DISABLE_AUTO_COMPACT=1` (per process; manual
      `/compact` still works) while the feature is on.
    - Threshold: by default the point where Claude Code itself would have compacted, read from the
      session's auto-compact window and percentage (`/autocompact`, `--autocompact`,
      `autoCompactWindow`, `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, as far as they can be read); or a
      percentage the owner sets. Context size from the transcript, as "Context now" already does.
    - At the threshold, once the current turn has ended: make the handover with the configured
      summarizer and open the new chat in the SAME account only (Off / Ask first / Automatic).
    - The new chat must show as linked to the old one (a continuation in the session list and
      Threads, through the existing handover provenance), not as an unrelated session. A real
      `--fork-session` would carry the full context and defeat the purpose, so link, don't fork,
      unless a fork can start from the handover text alone. The old chat stays open, marked handed
      over.
    Docs checked 2026-11-26: env-vars, hooks (PreCompact can block but not replace), statusline.
    Changed (owner, 2026-11-27): the handover continues IN PLACE by default, in the same tab and CLI process: at an
    idle prompt, through the Chat view's gate, Switch sends `/clear`, waits for the CLI's new session id (item 36's
    following), then sends the handover text as the first message; the new transcript is linked to the old one as
    its continuation (thread), and the old one is marked handed over. The same applies to the manual handover
    (dialog, `/switch-compact`). Settings › Handover makes Switch's compaction configurable: where it continues
    (this tab / a new tab), the summarizer, the focus text default, the agent for a new tab, and the automatic
    trigger (Off / Ask first / Automatic, threshold). Option kept as an idea only, not to build: write Switch's
    summary into the transcript as a compaction record so the session id stays; undocumented format, may be
    rejected or misread by the CLI, and against the rule that the app never edits a transcript.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 26 of "Reported after 0.1.0": **The conversation cannot be copied: no right-click menu, Ctrl+C does nothing** (owner,
    2026-11-26), in the Chat view's conversation (and the Session view). Expected: select text with
    the mouse across messages, Ctrl+C copies, right-click gives Copy, Select all and, on a message,
    Copy message / Copy as Markdown; code blocks get a copy button. Partly depends on the toolkit
    text work (item 14's pull requests); do after those are merged.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 27 of "Reported after 0.1.0": **The message box is too small** (owner, 2026-11-26): make it the size Claude Desktop uses: about
    three lines tall when empty, growing with the text up to roughly 40% of the view, then
    scrolling; a drag handle to resize is optional.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 28 of "Reported after 0.1.0": **More dark and light themes** (owner, 2026-11-26), inspired by editors and IDEs: e.g. a few dark
    (neutral dark, deeper near-black, a warm dark, a cool blue-grey, high contrast) and light (paper
    white, warm light, cool light, high contrast) palettes, each with matching terminal colours,
    previewed as swatches in Settings › Appearance; the Claude accent stays available on every one.
    Check whether the toolkit already offers themes so other apps share them.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 29 of "Reported after 0.1.0": **Smooth, fast transitions in Settings when switching category pages** (owner, 2026-11-26),
    short (about 120-160 ms), respecting the system's reduced-motion setting and the app's own
    animation switch; ideally the toolkit's existing page animation.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 30 of "Reported after 0.1.0": **Settings › Handover › Default agent is a plain text box** (owner, 2026-11-26): make it a picker
    over the same agent list the handover dialog already shows ("Default (Claude)" first, then the
    account's, project's and plugins' agents), per account where the lists differ. Same work as item 37.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 31 of "Reported after 0.1.0": **The colour picker does not apply the chosen colour** (owner, 2026-11-26; same in another app,
    so probably the toolkit's picker): the selected colour's code is shown but not applied when
    clicking outside, and there is no confirm button. Expected: a clear Apply/OK and Cancel, Enter
    applies and Escape cancels, and clicking outside either applies (with the value visible) or is
    clearly a cancel; whichever, consistent with the toolkit's other popups. Report to the toolkit
    session; the app takes the fix through the pin.
    Toolkit status (toolkit session, 2026-11-26): TextField mouse selection and its menu are PR #55
    (`textfield::Pointer`, `FieldHit::cursor`, `TextField::context_menu`/`apply_context_action`,
    `selection_for_export`, `clicks::ClickCounter`); the colour picker fix (item 31) is in work on
    fix/colour-picker-confirm. Already on the toolkit's main at 137121c: `theme::Palette`, `tokens`
    (high contrast), `appearance` schemes (dark, light, warm, cool) for item 28, and
    `anim::PageTransition` plus `settings::pages::Form`'s `draw_animated` for item 29. No terminal
    colour schemes yet (toolkit roadmap T7). CS1's review fixes are fbfc5ee (safe to move the pin,
    page fades over the translucent terminal included).
- (found fixed on 2026-12-06 cleanup; closed by the owner 2026-11-26 ("Continue with email" works)) Item 33 of "Reported after 0.1.0": **"Open Desktop as <account>" shows the sign-in screen for the further accounts** (owner,
    2026-11-26); only the first account opens signed in. By design so far: a further account's
    Desktop runs as its own profile (`--user-data-dir=<desktop_dir>`, `launch.rs desktop_launch`),
    whose sign-in is separate from that account's CLI sign-in and is never copied. To find out: does
    a sign-in in that window complete and stay (then: say so in the app, "Sign in once in this
    window"), or does the browser's return to the desktop app land in the first account's running
    instance instead (then the profile can never be signed in while the first one runs, and Switch
    must say so or close and reopen in order)? Fonts (item 32): the toolkit queued FN1 (font list
    with monospace flag), FN2 (settable interface and mono font), FN3 (font picker row) with the
    owner's yes; build item 32 after they land.
    Tried by the owner (2026-11-26): the browser's return opens another desktop instance (the
    first profile), as suspected. With an email sign-in that instance shows a code, which can be
    pasted into the window Switch opened, and the further account then works. With Google sign-in
    the return signs in the other instance instead, so the further profile cannot be signed in that
    way. To do: in the further account's Desktop window, Switch says once: "Sign in with your email
    address (the same address as the Google account works), then paste the code shown in the other
    Claude window here". Check whether "Continue with email" for a Google-made account reaches the
    same account; and whether `claude://` can be routed to the right profile at all (likely not:
    the protocol handler always starts the default profile).
    Closed (owner, 2026-11-26): "Continue with email" with the Google account's address gives the
    code and reaches the same account; no further work needed.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 34 of "Reported after 0.1.0": **The Markdown side panel is too narrow** (owner, 2026-11-26): let it be wider: a draggable
    divider between conversation and panel (width remembered), and toolbar options for reading width
    as in the mdview app (narrow / medium / wide / full, or its exact set; reuse the toolkit's or
    mdview's control if it is shared). Also seen in the same screenshot: a bare `CHANGELOG.md` in an
    answer opened the session folder's file (kweb-mail's), while the answer meant another
    repository's; a relative name is resolved against the session's folder only. Consider showing
    the full path in the panel's title and, when the answer's recent tool calls name a file with that
    name elsewhere, preferring that one or offering both.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 35 of "Reported after 0.1.0": **Details panel: MCP tasks are missing, and every item should show its work** (owner,
    2026-11-26). The CLI's Background view lists MCP tasks (e.g. `workers/run`, working,
    job id, running time, last tool); the Details panel shows none. Add them (a tab of their own or
    under Tasks/Agents), live, with status, running time and the last step. For every item in the
    panel (tasks, agents, shells, MCP tasks, outputs) the owner wants to open its work: an agent's
    conversation and tool calls (its sidechain transcript), a shell's output, an MCP task's progress
    and final result. First find where the CLI records MCP tasks (transcript records, the task
    output files, or only in memory; for the OpenCode bridge `result` could be read only
    through the CLI) and read what is on disk; never call a tool to get it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 36 of "Reported after 0.1.0": **"Session changed in the terminal. Reopen the session to attach its transcript"** leaves the Chat
    view refusing to send ("could not be verified") until the session is reopened (owner's
    screenshot, 2026-11-26). When the change is the CLI's own (`/clear`, compaction, `/resume` in
    that tab), the live record names the new ID for the same process: follow it automatically and
    attach the new transcript (linked to the old one), and keep the refusal only for a change Switch
    cannot explain. Related to item 24.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 37 of "Reported after 0.1.0": **The default agent in Settings › Handover accepts any name** (owner, 2026-11-26). The owner set
    it to `deepseek-flash` meaning the model that writes the handover; the new chat then failed with
    `--agent 'deepseek-flash' not found. Available agents: claude, claude-code-guide, Explore, …`.
    Two settings read alike: the agent the new Claude Code chat starts as, and the OpenCode model
    that writes the summary (`model` in config, here `deepseek/deepseek-flash`). Make the default agent
    a list of the agents the target account really has (as the dialog's picker), with "None (plain
    Claude)" first; label the two rows plainly ("New chat starts as" / "Summary written by"); a saved
    name that no longer exists is shown as missing and not passed, with a notice, rather than failing
    the launch.
    Item 14 update (toolkit session, 2026-11-26): toolkit main `7fd559f` has it (PR #55, 906d7c7):
    `textfield::Pointer` (click, drag, Shift+click, double/triple click, edge scroll), `FieldHit::cursor`,
    `TextField::context_menu` / `apply_context_action`, `selection_for_export`, `MAX_PASTE_BYTES`
    (64 KiB), `clicks::ClickCounter` for the composer, and Windows clipboard writes through a real
    owner window (may explain clipboard failures here). Also PR #56 (54a7e84) glyph bounds. To finish
    item 14: move the pin from 137121c to 7fd559f and wire the search box, name dialogs, new session
    and settings fields to it. Waiting for the owner's go.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 38 of "Reported after 0.1.0": **Answer Claude's questions in the Chat view** (owner, 2026-11-26, screenshot: an AskUserQuestion
    menu "Who builds" with four options, "Type something" and "Chat about this", shown only in the
    terminal drawer). This is mock-up C, now wanted for questions. Today the drawer sometimes opens
    for a question and sometimes not, the conversation shows "Working… (3m 11s)" while Claude is
    waiting for the answer, and the composer says "Open the terminal to check". Wanted: the question
    as a card in the conversation, built from the transcript's AskUserQuestion tool call (header,
    question, options with descriptions, multi-select where set), not scraped from the screen; a
    click answers it by sending the option's keys only after the screen shows that same menu (fail
    closed, say why); "Type something" and "Chat about this" as a text field in the card; the working
    line says "Waiting for your answer" instead of Working; the drawer opens by itself only when the
    card cannot be answered from the chat. Permission questions stay terminal-only unless decided
    otherwise (DESIGN.md: no generated permission answers). Also in the screenshot: the conversation
    above was empty in a fresh handover session (check that the Chat view attaches to the new
    transcript).
    Forms done (2026-11-27): several questions and multi-select ones are answered from the card too
    (DESIGN.md, "Forms"): picks in the card, then one Submit that drives the CLI's form key by key
    and presses "Submit answers" only once the review matches. Checked: unit tests over screens
    recorded from Claude Code 2.1.332 (a two-question form with a multi-select first, its typed
    "Type something", the Next row, the second question and the review; one multi-select question
    with its Submit row and review; two single-choice questions and their review) and over a scripted
    terminal for the whole run and each way it stops. Not checked: the card has not been seen or
    clicked in the running app; a form has not been driven end to end by the app against a live CLI
    (the recorded screens were reached by hand-written key scripts); a typed answer on a
    single-choice question inside a form (its row with text is not recorded, so only that the text
    is on that row is checked); a multi-select as the last of several questions (its row is assumed
    to read "Submit", "Next" is accepted too); a typed answer long enough to wrap.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 39 of "Reported after 0.1.0": **A tab rename is a label only** (owner, 2026-11-26: renamed the toolkit session's tab to "toolkit"; search
    does not find it and other sessions cannot reach it by that name). "Rename tab…" (`tabcontrols.rs`, dialog in
    `dialogs.rs:549`) sets `Tab::rename` in memory only: it is not in `terminal-tabs.json` (lost on restart), not in
    the session marks (so the list and search do not know it), and Claude Code's live name for the session stays the
    derived one (`~/.claude/sessions/<pid>.json`: `"name":"anim-03","nameSource":"derived"`), which is what
    ListAgents and SendMessage use. Wanted: renaming a tab that runs a Claude session renames the session: the
    session mark (list and search), the saved tab, and Claude Code's own name through the CLI's `/rename <name>`,
    sent only through the Chat view's usual gate at an idle prompt (never into a running turn or a menu), so the
    transcript is still never edited by the app. Check first whether `/rename` updates the live name other sessions
    see (not verified); a plain terminal tab keeps a label-only rename.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 40 of "Reported after 0.1.0": **`/switch-handover:switch-compact` opened a new window when it finished** (owner, 2026-11-26). The skill runs
    `claude-switch compact --session <id> --open`; the new chat came up in a window of its own instead of a tab of the
    running Claude Switch. Wanted: when Claude Switch is running, the new chat opens as a tab in that window (the same
    account and, if the source session runs in one of its tabs, beside it), as the app's own handover does
    (`compact_open.rs` `open_handover_tab`); a new window only when Switch is not running, and then the Switch window,
    not a bare console. Find what `--open` launches today (`compact_cli.rs`, `compact_runner.rs`, `run.rs`
    `CREATE_NEW_CONSOLE`) and how a second process can hand the request to the running one.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 41 of "Reported after 0.1.0": **"Could not save session marks: marks.json changed on disk. Restart before saving marks."** (owner, 2026-11-27,
    screenshot). Cause seen: two Claude Switch processes ran at once, the owner's window and the one
    `compact --open` started (`--compact-open-window`, item 40); each holds its own copy of the marks and the second
    save is refused (`crates/core/src/marks.rs` `save`). Item 40 removes the usual cause; also make the save hold
    with two writers: under the existing lock, re-read the file and apply only this process's own changes (per
    session and field) onto it, refusing only a true conflict (both changed the same field) with a plain message; never
    ask for a restart. Same check for settings (`config.rs`: "Settings changed on disk").
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 42 of "Reported after 0.1.0": **Answer permission prompts in the Chat view** (owner, 2026-11-27, decided: "give that up, otherwise all I see is
    that chat has stopped. convenience trumps"). This replaces DESIGN.md's rule that permission prompts are answered
    only in the terminal. Wanted: when the CLI asks to allow a tool (edit, bash, MCP, web fetch, plan approval and
    the like), the Chat view shows a card with the tool call from the transcript (command, file and diff, MCP tool
    and arguments) and the exact choices the CLI offers (Yes / Yes and don't ask again for ... / No, with the text
    field for telling Claude what to do instead), and the working line says "Waiting for your approval" instead of
    Working. Safety kept where it costs nothing: the card's choices come from the screen's own menu; a click sends
    keys only while the screen shows that same prompt for that same tool call (fail closed and say why, never a
    blind keystroke); the app never answers by itself, and nothing is pre-selected. Built on item 38's question
    card. Update DESIGN.md's rule with the owner's reason.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 43 of "Reported after 0.1.0": **The composer's Context and Effort chips are stale or empty** (owner, 2026-11-27, screenshot: "Effort —",
    "Context 275k" after a /compact, with "could not be verified" beside them, item 36).
    - Context: the figure comes from the last assistant turn's usage, so after a compaction it keeps the
      pre-compaction size until the next answer. On the transcript's compaction record (`compact_boundary`, with
      `compactMetadata.preTokens`; check the real shape in a transcript, read-only) show the size as unknown
      ("Context — after compact") or an estimate from the summary, and take the real figure from the next turn.
      Same in the Session view and wherever "Context now" shows. Also check that /compact in a tab does not change
      the session id (if it does, item 36 covers following it).
    - Effort: the chip only learns the level from an `/effort` reply in this session (`submission/report.rs`
      `reported_effort`), so a fresh session shows "—". Show the level the session started with, from the same
      sources the CLI uses, in its order (the `--effort` flag the tab was started with, `CLAUDE_CODE_EFFORT_LEVEL`
      or the like in the tab's environment, `effortLevel` in the account's and project's settings, else the model's
      default, marked as default); check the names in Claude Code's docs. Read-only, never written.
    - Seen 2026-11-27: `/effort` typed in the terminal ("Set effort level to medium (saved as your default for new
      sessions)") left the chip at "—". Cause in code: `observe_cli` reads reports only from the screen and only
      while `tracking`, which `CliReport::begin` turns on just for a command the Chat view itself sent; a command
      typed in the terminal is never read. The transcript holds the reply as a `<local-command-stdout>` record: read
      the newest "Set effort level to …" and "Set model to …" from the transcript, whoever typed the command, and
      keep the screen reading only for the chip's own confirmation.

Audit 2026-11-27 (read-only, cc-opus): what still sends the user to the terminal. Owner's rule for all of these: the Chat view must cover everything the CLI does; convenience over the old terminal-only rules (item 42). Each keeps the one safeguard: keys are sent only while the screen shows the matching prompt or menu, the choice is picked by its row text, and anything unexpected fails closed with a reason and an Open terminal button.

Additions to item 42 from the audit: fail closed for two pending tools at once, a background-subagent prompt, or rows
    that differ from the pending `tool_use` input; keep the dangerous-`rm` 2-minute countdown visible; the Tab comment
    field; find out whether number keys or arrows+Enter select. `attention.rs` already recognises the prompt layout.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 44 of "Reported after 0.1.0": **Plan approval card**: the ExitPlanMode plan from the transcript as Markdown with the CLI's options as buttons,
    under item 42's gate; an option is offered only when the screen shows it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 45 of "Reported after 0.1.0": **Permission mode chip**: show the mode (footer `⏸ plan mode on`, `⏵⏵ accept edits on`, or a transcript field if
    one exists); a click sends one Shift+Tab (`CSI Z`) at a verified idle empty prompt, the next only after the
    indicator changed; unreadable indicator stops.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 46 of "Reported after 0.1.0": **Keep line breaks in messages**: today the send turns line feeds and tabs into spaces. Paste with line feeds in
    the bracketed paste and press Enter only after the input row shows the text or its `[Pasted text #n +N lines]`
    marker, as the picture send does.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 47 of "Reported after 0.1.0": **Command results and shell mode in the conversation**: `<local-command-stdout>` and `<bash-input>`/`<bash-stdout>`
    records as mono cards under their command (filtered out today, `prompt_clean.rs`); interactive panels get a
    card; a `!` toggle in the composer once shell mode by paste is verified.
    **Done.** The `!` toggle (2026-11-28, `feature/redesign-fixes`): `!` in the empty box, Enter only once
    the input shows `! command`; to record with `recorder compat` script `shell-paste` before it is trusted.
    Before that (2026-11-27, branch `fix/items-47-tools`). The records were already read into
    finished rows (`transcript/local.rs`); this pass gave them item 71's quiet look. One-line replies (at most 140
    characters, which covers the shapes found read-only in this machine's transcripts: "Set model to …", "Goal
    set: …", "Settings dialog dismissed", "Reconnected to …") sit on their command's row. Longer output
    (`/context`) and shell output are muted mono cards under the row. They now get their real height (before,
    an always-open output or plan card kept a one-line height and was drawn over the rows below) and fold on a
    click. A shell output's first-line indent is kept (`git status --short`). An empty `<local-command-stdout>`
    no longer leaves its command's name to label the next output. Real transcripts also hold shell mode as
    one record with two text blocks (`<bash-input>` then `<bash-stdout>`). The reader stopped at the first
    block and lost the output; it now reads every block. Checked: parser, reader and row unit tests (the
    shapes copied from real records), plus a bitmap test with `/model`, `/context` and two shell commands
    (one failing) in light and dark, whose pictures were looked at. The `!` toggle was not built then. Shell mode
    by paste was not checked against a real Claude Code: that needs an interactive CLI session driven
    through a terminal, which this pass did not start. Nothing was seen in the running app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 48 of "Reported after 0.1.0": **CLI menus and dialogs as cards**: any menu, picker or startup dialog the CLI shows (the native /model and
    /effort pickers, /config, /permissions, /mcp, folder trust, the fullscreen offer, settings errors, MCP sign-in
    and elicitation, the rate-limit menu) is copied from the screen into a card with its rows as buttons, answered
    under item 42's gate; a menu Switch cannot read shows its rows read-only with Open terminal. Replaces the
    DESIGN.md rule that menus stay in the drawer.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 49 of "Reported after 0.1.0": **Rewind from a prompt bubble**: "Rewind to here…" on user bubbles; Esc Esc at a verified empty prompt, Up until
    the highlighted row equals the chosen prompt, the action chosen by its row text, every step re-verified; build
    after 42 and 48 have proven the gate.
    Built (2026-11-27) before 42 and 48 were proven live: both are built and unit-tested, but neither card has been
    driven against a live CLI by the app, so this one uses the same verified-gate rules without that proof. "Rewind
    to here…" is in the conversation's right-click menu over a typed prompt (DESIGN.md, "Rewind"). Checked: unit
    tests over screens recorded from Claude Code 2.1.332 in a scratch folder (Haiku, 100 x 40): the idle prompt, the
    list opening on "(current)", each Up, the choices without and with code changes (and the highlight moved down),
    the input holding the prompt after "Restore conversation", Esc from the choices back to the list and from the
    list back to the prompt, a prompt of several lines and a long one as the list cuts them; Up at the top changes
    nothing (recorded). Not checked: the menu item and the card have not been seen or clicked in the running app; a
    list long enough to scroll (the one-row scroll rule is untested); what "Summarize from here", "Summarize up to
    here" and "Never mind" lead to (each is done once the rewind screens are gone); prompts with pictures or pasted
    text markers in the list. Done (2026-11-28): the reader shows the active branch only, the chain from
    the newest record back through `parentUuid` (DESIGN.md, "Rewind"), so the rewound turns go once the next
    prompt is written (the CLI appends nothing on the rewind itself, so they show until then). Checked by unit
    tests over made-up transcripts: a rewind, a rewind to the first prompt, a fork's copy, tool results recorded
    against their own call, progress and hook records off the chain, sidechains and a subagent's transcript, a
    compaction boundary, the bounded slice and history paged in, records without links. Not checked: against a
    live rewind in the app.
    Done (2026-11-28): the Tasks, Agents, Shells and Files pages follow the active branch too (DESIGN.md,
    "Rewind"); an agent, shell or MCP task from a replaced turn stays while it is known to run. Checked by
    unit tests: a rewind (plan, ended and running shells, finished and running agents, a new plan after
    it), a fork's copy, a compaction (and a rewind after it), the bounded slice with history paged in, and
    the panel's sections through the worker (the written file, the plan and the ended shell go).
    Review (2026-11-28): whether Claude Code's own task list also drops a replaced turn's tasks on a
    rewind is not recorded; Chat drops them, as the conversation drops the turn, and DESIGN.md says
    so. `recorder compat` script `rewind-task` (not run yet) creates a task with TaskCreate in the
    turn it then rewinds and copies Claude Code's task files (`taskfiles`) before, right after and
    after the next prompt; its expectations are that assumption.
    First recording (2026-11-28, 2.1.332, Haiku), 6 of 9: no task was made, as Claude Code offers
    TaskCreate in an interactive session only to some models or with `CLAUDE_CODE_ENABLE_TODO_TOOLS`
    (the model searched for it and got "No such tool available"); and the restored prompt wrapped onto
    two input rows, Ctrl+U cleared only the row under the cursor, and the rest went out with the next
    prompt. The script now sets that variable (a new `#: env` header of `recorder compat`), uses a
    prompt that fits on one row, and checks the input read back after the restore and empty before
    the next prompt. To be recorded again.
    Second recording (2026-11-28, 8 of 10): the task was made, and Claude Code keeps it in its own task
    files right after the rewind and after the next prompt, so Chat's assumption was wrong. The Tasks
    page now keeps a replaced turn's native tasks, marked "from a rewound turn" while their state comes
    from there; a TodoWrite plan likewise (that recording made no todo list, so Claude Code's is not
    known). Expectations updated to the recording; 10 of 10 on it offline.
    Review (2026-11-28): a file written or edited in a replaced turn now stays in the Files list, marked
    "from a rewound turn" (its edit rows are text, with nothing to go to), since a conversation-only
    rewind leaves the change on disk and the transcript does not say whether the code was restored.
    Review fixes (2026-11-28): a prompt counts as replaced only when the chain's own next record at
    its parent is a typed prompt too, so a recap or notice written after a new prompt but linked to
    the previous turn no longer hides that prompt with its turn; the branch change rebuilds the shown
    items without a new reader generation (history pages, pictures and prompt recall go on); each
    line is parsed once. `recorder compat` script `rewind-send` (not run yet) rewinds to the second
    of two prompts, sends a third and checks that the reader shows the first and third only.
    Review fixes (2026-11-27): every key on the choices needs them to quote the chosen prompt (the CLI could have
    been moved to another prompt whose choices read the same), and Enter on the list needs the rows under the chosen
    prompt to be the later prompts one for one (slash commands, which the list does not show, left out), so a list
    that leaves a prompt out stops instead of taking an earlier prompt worded alike.
    A key held back (a dialog over the window) no longer waits forever: the step's deadline still holds, and a second
    Esc that cannot go within about 0.75 s of the first stops the rewind rather than going late.
    "Rewind to here…" is offered only on prompts the list shows (not on slash commands such as `/context`, which
    Claude Code 2.1.332 leaves out of it). A rewind that stops with its list on screen closes it with one checked Esc
    and says so, or says the rewind screen is still open (its choices are on screen, or no key could go). A question,
    permission prompt or CLI menu takes the card from a stopped rewind, whose notice comes back afterwards.
    Re-review (2026-11-27): a rewind that stopped with its screen still open keeps its card (why it stopped, and
    that the screen is open) over the generic panel card while that screen shows, and goes once it is gone.
    A Cancel that times out with the list still on screen sends no closing Esc on top of its own; it says the
    screen is still open.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 50 of "Reported after 0.1.0": **Thinking, hook and memory notices**: thinking blocks collapsed as "Thought" where readable; hook errors,
    blocked prompts, stop-hook feedback, memory notices and session recaps as small notice rows from their system
    records (catalogue the subtypes the current CLI writes first).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 51 of "Reported after 0.1.0": **TaskCreate/TaskUpdate in the Tasks tab** beside TodoWrite, reusing `handover/native_tasks.rs`.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 52 of "Reported after 0.1.0": **Composer conveniences**: `@` file autocomplete over the session folder; Ctrl+R search over earlier prompts; the
    CLI's grey next-prompt suggestion as a chip that fills the composer (never sends Tab).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 53 of "Reported after 0.1.0": **Background controls**: "Run in background" on a running Bash row (Ctrl+B, only while the CLI shows its hint and
    that tool alone is pending); "Stop agent" through the CLI's agent panel under the same rules.
    Done (2026-11-27): Run in background now needs the CLI's "(ctrl+b to run in background)" row under that call's own
    `Bash(command)` row and ends on "Running in the background" or the call's end; Stop agent is a card row per
    running background agent, driven ↓, ↓ to the agent, `x`, Esc (DESIGN.md, "Background controls"). Checked: unit
    tests over screens recorded from Claude Code 2.1.332 in a scratch folder (Haiku, 100 x 40): the Ctrl+B hint and the
    backgrounded row; two background agents in one run through idle, list open, each highlight, stopped and closed;
    the list mid-turn beside a running shell command; Esc in the list does not interrupt a running turn (recorded,
    not a test). Not checked: the card has not been seen or clicked in the running app; PowerShell's row (assumed
    `PowerShell(command)`); an agent whose description the list cuts with "…" (not offered); how a finished agent's
    row reads (not offered); offering a second stop while the hint row reads "↓ to resume subagent" (not offered);
    the sidecar `.meta.json` of 2.1.332 has no `finished` field (it has `stoppedByUser`), so the transcript never
    knows an agent finished and the screen decides.
    Review fix (2026-11-27): terminal input, Cancel, or switching the tab to the terminal stops any card key sequence
    in flight (an answer, a form, Ctrl+B, Stop agent, a rewind) before its next key, with a notice, instead of letting
    it resume later from a screen it no longer knows.
    Re-review (2026-11-27): only an answer stopped before its Enter marks its prompt as one for the terminal; an
    interrupted Ctrl+B or Stop agent leaves a notice only (it goes when the card shows something else, so a later
    permission prompt is still answered from the card), an answer whose Enter went ends quietly, and an interrupted
    rewind keeps its notice on its own card. Mouse moves without a button no longer count as terminal input (they stopped a
    rewind or form when the pointer crossed the drawer with mouse tracking on), and wheel reports no longer stop card
    key sequences; clicks still do, since they can pick a row in the CLI.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 54 of "Reported after 0.1.0": **Esc for more than Stop**: Stop's once-per-turn Esc rule is kept for Stop; Esc for leaving a menu or declining a
    prompt goes through item 42/48's gate.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 55 of "Reported after 0.1.0": **The working line jumps sideways as its spinner animates** (owner, 2026-11-27, screenshot "✢ Billowing… (13s ·
    ↓ 1.1k tokens)"). The CLI's spinner glyphs (· ✢ ✳ ✶ ✻ ✽) have different widths in the interface font, so the
    word after them moves with each frame; the counters (seconds, tokens) shift the rest too. Draw the glyph in a
    fixed-width slot (the widest glyph of the set, centred) and start the text at a fixed x; use tabular figures, or a
    fixed slot per counter, so changing digits do not move what follows (`view/working.rs`, and the Session view's
    copy of the line).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 56 of "Reported after 0.1.0": **Done (branch `fix/items-56-59`): search and group sessions by meaning.** Settings › Sessions › Search by
    meaning (off by default): the model is Claude Haiku via the CLI on the workers' account (Suggest names' isolated
    run) or an OpenCode model (the handover summarizer's isolated run, its own tool-less agent); List models fills
    the choice. Palette: "Summarize sessions for search by meaning…" (confirmed; sends Suggest names' payload for up
    to 100 visible, not hidden, stale sessions in requests of 20; keeps summary, keywords and subject per session
    in `meaning.json`, re-sent only when the prompts change) and "Ask about past sessions…" (confirmed; sends the
    question and the kept summaries only; the answer is kept and repeated without a request). With it on, the
    list's search also matches summaries locally, Details shows "About", and Topics gets a "By meaning" grouping
    by subject across projects. Everything runs on a worker job with Cancel; DESIGN.md, Session organization.
    Checked: core tests with a fake model (payload identical to Suggest names', batching, unchanged sessions not
    re-sent, partial results kept on failure and cancel, answer parsing and cache, local matching of "where we
    fixed push"), window tests on the demo source (off by default, confirmation text names model and data, index
    → search → Topics by subject, question → kept answer without a second request, Cancel), the OpenCode search
    agent's config, fmt, clippy and the workspace tests. Not checked: any real Claude or OpenCode request (none was
    made during development), answer quality of a real model, the dialogs and the Settings rows by eye in the
    running app, and timing with a large `meaning.json`.
    Review fixes (`fix/review-meaning`): the subjects sent with a Summarize request now come only from visible, not
    hidden sessions (they came from every kept summary); sessions with no readable prompt or no answer get a
    marker, so they are no longer re-sent and offered on every run and "Nothing to summarize" is reached.
    Second review fix: a request whose answer parses to nothing (prose, a refusal, cut-off output) now fails the
    run and marks none of its sessions, and a "not answered" marker is retried when another model is chosen.
    Original request: **Later: search and group sessions by meaning** (owner, 2026-11-27: "agent selectable like compact in settings.
    later item. not now."). Today search is literal text and Related is word overlap (DESIGN.md, Session
    organization). Wanted: a search that finds a session by what it was about ("where we fixed push"), questions
    about past sessions, and grouping by meaning across projects. Done by a model the owner picks in Settings, the
    same way as the handover's summarizer (an OpenCode worker/model or the Claude CLI), opt-in, sending only the
    excerpts "Suggest names" already sends, with a confirmation before a run that sends anything. An on-device
    embedding model was the alternative offered; not chosen.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 57 of "Reported after 0.1.0": **Better handovers: a fitting focus chosen by itself, and a sharper fixed format** (owner, 2026-11-27, from a
    cc-fable review of six real handovers: sections cut mid-word at 800 characters, "Standing instructions" turned
    into a to-do list, a permission guessed ("presumably approved"), job and session ids missing, space spent on
    finished history, the focus echoed back, rarely who decided).
    - Focus chosen by itself, not presets (owner): Switch picks the focus that fits the session from the transcript,
      locally and without a model: a coordination session (most tool calls hand work to workers or agents, few
      edits of its own), non-code work (no edits of code files; e.g. subtitle or CAD tools and files), else the
      default. The dialog shows which kind was picked and the text, editable; the user's own focus text replaces it;
      Settings › Handover lets each of the three texts be edited and reset. The three texts, verbatim:
      - Default: "The reader continues this work unattended and remembers nothing. Put the newest first, so anything cut off is the oldest; leave out finished history. stands: each background job, worker or review still running or unread, with its job/session id, worktree, branch and last commit; uncommitted or unpushed work; where a merge stopped. decisions: who decided (user or assistant) and why; mark them settled. instructions: only rules still in force, in their latest form; no next steps; never assume a permission was given. open: promised follow-ups with their trigger; recorded requests not yet done, by number. Do not restate this focus."
      - Coordination: "This session coordinates workers and writes no code itself. stands: one line per worker or job: id, model, worktree, branch, brief file, state (running, finished unread, reviewed, merged) and what was promised when it reports; the merge order and where it stopped. instructions: which model does which kind of work, as last set, and other rules still in force. Leave out what the workers changed in the code. Newest first. Do not restate this focus."
      - Non-code: "No code here. stands: the file or job in hand, how far it got (episode, line, part), what was applied and what was only proposed. decisions: terminology, style and guideline choices with their reason, so they stay consistent. instructions: rules still in force, such as what may be edited and what is read-only. open: checks and corrections still owed. Newest first. Do not restate this focus."
    - Fixed prompt and sections (`crates/core/src/compact.rs`): a seventh field "In flight and promised" (jobs,
      workers, reviews with id, worktree, branch, state; "when X reports, do Y"); "instructions" defined as rules
      only; the cut at about 1,500 characters on a line boundary with a visible `[cut]` (still asking for 800); tell
      the summarizer it sees assistant text only and the user's prompts are appended, and never to infer that a
      permission was given or a rule lifted; when partial summaries conflict the later wins and items a later part
      shows done are dropped; Files leaves out temp and scratchpad paths and keeps about the 30 most recent; the
      task list is marked as possibly stale.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 58 of "Reported after 0.1.0": **Pictures in the conversation as thumbnails, as in Claude Desktop** (owner, 2026-11-27, screenshot: a tool
    result's picture shows only as a bar "Picture · Tool result picture 1"). Show every picture in the conversation
    (the user's pasted pictures, pictures in tool results such as screenshots and Read of an image) as an inline
    thumbnail at a bounded size (about 240 px on the long side, aspect kept), decoded off the window thread and
    cached, with the label as its caption; a click opens it enlarged (the existing viewer). Same in the Session
    view. Keep a placeholder with the reason when a picture cannot be decoded or is over the size limit.
    Other embeds (owner: "make it clear what other embeds are"): every non-text item in the conversation says what
    it is at a glance, with an icon and a plain kind label instead of a generic bar: PDF or document (name, pages
    if known, Open), file attachment (name, size, Open / Show in folder), link or artifact (title and host, Open),
    pull request (repo and number), saved output file, Markdown file (opens the side panel), audio or other binary
    (kind and size). Where a cheap preview exists (a picture, the first page of a PDF if the toolkit can render it),
    show it as the thumbnail; otherwise the icon. The Details panel's Outputs uses the same labels.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 59 of "Reported after 0.1.0": **Done (branch `fix/items-56-59`, owner: "full 59"): OpenCode as a tab type and as a handover target.** Palette
    "New OpenCode tab…" (folder-only picker) starts the owner's normal OpenCode (own config, plugins, Magic Context;
    Claude Code variables stripped) as a terminal tab with its own label and glyph and no account, transcript, live
    record, send gate or Chat view. The handover preview's "In OpenCode" opens one in the source folder beside the
    source tab with the handover as `--prompt` (checked: `opencode --help`, v2.4.1, `opencode [flags] [<directory>]`,
    `--prompt`, `--continue`); long or option-like text becomes a request to read the saved handover file. Restore:
    running OpenCode tabs are saved by folder and reopen with `--continue` (the folder's last OpenCode session; the
    first prompt is never repeated). DESIGN.md, Terminal tabs. Checked: unit tests for the launch (args order, no
    OpenCode overrides, Claude variables and PWD removed), first-prompt rules, the folder-only dialog opening a
    non-Claude tab, placement beside the source tab with no marks written, and save/decode/restore of OpenCode
    rows beside Claude rows; fmt, clippy, workspace tests. Not checked: starting the real OpenCode TUI in a tab
    (only `--help` was run, in a scratch folder), whether `--prompt` submits at once or waits for Enter, how
    `--continue` behaves in a folder with no OpenCode session, the button and dialog by eye, and the `compact
    --open` CLI and auto-handover, which still continue only in Claude.
    Review fix (`fix/review-meaning`): two OpenCode tabs of one folder both reopened `--continue` onto the same
    session; now only the first per folder does, the others start fresh (OpenCode's session id could not be learned
    without a model request; see DESIGN.md). A never-used tab that is first in its folder still reopens the
    folder's last session.
    Original idea: **Maybe, idea only: OpenCode as a tab type, and as a handover target** (owner, 2026-11-27: "opencode makes more
    sense as a tab ... leave this as a maybe idea"). A "New OpenCode tab" entry with the folder picker, running the
    owner's normal OpenCode (Magic Context enabled, unlike the bridge's jobs), and "Continue in OpenCode" sending the
    handover text as its first prompt, e.g. when a Claude account hits its limit. Codex CLI support was considered
    and not chosen: every layer of the app is Claude Code specific (accounts, transcripts, live records, the send
    gate's screen rules). Decided 2026-11-27: build it all.
    **Design proposal (2026-11-27; built as above, except restore, which reopens with `--continue`).**
    - *New OpenCode tab*: a palette and New-menu entry that opens the existing New session folder picker without
      the account choice, then starts a tab like "New shell tab" does: `launch::shell`'s sanitized environment
      (Claude Code variables stripped) with `opencode_cli::find_program()` as the program and the folder as cwd.
      No `OPENCODE_CONFIG_CONTENT`, `OPENCODE_DISABLE_CLAUDE_CODE` or project-config override, so the owner's normal
      config, plugins and Magic Context apply; label "OpenCode · <folder>"; ended tabs show "(ended)" as shells do.
    - *What a non-Claude tab must skip* (most of it already does for shell tabs, which have no session id):
      accounts (no account picker, colour, usage or "Open as"; OpenCode has its own providers); transcripts and
      the session index (OpenCode keeps sessions in its own store, so the tab is never a row in Recent, Threads,
      Related or search, and cannot be resumed, copied or archived); live records and `running.rs` (no
      already-running safeguard; closing the tab is the only stop); the send gate and the Chat view (both read
      Claude Code's screen and transcript; the tab is terminal-only, the Chat/Session view toggle disabled);
      handover, auto-handover and the Details panel's Tasks/Files/Agents. Tab restore would reopen only "OpenCode in
      <folder>" (a fresh start, not the conversation) or nothing; the latter is simpler. The work is one tab-kind
      flag checked where tabs with a session id are assumed today, not a new abstraction layer.
    - *Continue in OpenCode*: a third choice beside This tab / A new tab in the handover preview. It needs the TUI's
      first-prompt flag (`opencode <folder> --prompt <text>`, to be confirmed with `opencode --help` on this
      computer before building), the same long-text rule as Claude (above ~15,000 UTF-16 units pass a short prompt
      that names the saved handover file), and optionally `--model` from a picker. No provenance in `marks.json`
      (there is no Claude session to link), and the Claude source session is left as is.
    - *Effort*: the tab about a day (launch, menu entry, guarding Chat view/Details/restore against the new kind,
      tests); Continue in OpenCode another half day once the prompt flag is verified. Risk is low because shell
      tabs already prove the non-Claude path; the main cost is auditing every `session`-assuming code path.
    - *Recommendation*: build the plain OpenCode tab first, terminal-only, no restore, as the owner's fallback when a
      Claude account hits its limit; add Continue in OpenCode only after the prompt flag is confirmed, and do not
      try to index or chat-view OpenCode sessions (that would be the Codex-sized rewrite already rejected).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 60 of "Reported after 0.1.0": **Clearer names for the two archives** (owner, 2026-11-27: yes). Settings › Sessions "Show archived sessions"
    becomes "Show sessions archived in the desktop app" (help: "Claude Desktop's own archive. Switch's Archive is
    separate."); the Archived chip becomes "Archived here"; the details row "Archived: yes, in the desktop app"
    becomes "Desktop archive: yes", so "Archived" alone always means Switch's archive. Update README, DESIGN and
    the wiki's Sessions and Settings pages.
- (found fixed on 2026-12-06 cleanup; Done on fix/item-61 (`compact --open --background`)) Item 61 of "Reported after 0.1.0": **`/switch-compact` blocks the chat, and its report sets the agent going again** (owner, 2026-11-27). Compact and
    open should run in the background: the skill starts `compact --open` and ends its turn at once, and the result
    (the new tab, or the failure) is shown by Switch, not reported back into the old chat as a tool result the agent
    then acts on. The old session must not resume its tasks because a handover finished. Seen with it: "claude-switch
    compact: Could not read the transcript." on a 112 MB transcript. Cause: the `claude-switch` on PATH was built
    before `a6d6b84` (64 MiB limit, now 2 GiB); current `main` reads that transcript. The CLI and the automatic
    handover now say why a read failed instead of dropping the reason.
    **Done** (2026-11-27, branch `fix/item-61`): `compact --open --background`, which the skill now runs, does the
    quick checks (consent, OpenCode, session, account), reads the focus file, writes an app-named job file to the
    temp folder and starts `compact --background-job <name>` through the window's fixed ShellExecute bootstrap (no
    console, no inherited handles), then prints one line and exits. The detached process revalidates the job with
    the same parser and runs `compact --open`; the result is the tab or the continuation in place, a failure is a
    notice in the running window (a new pipe request kind that only shows text) or a message box when no window
    takes it. The window now also shows a handover request it could not load. The skill tells the agent to report
    the one line and end its turn, not wait, poll, retry or resume. Owner's decisions (2026-11-27), built: a
    dropped Settings default agent is an info notice in the window (same pipe request kind, a note version); no
    fallback to the blocking call; each window start removes job files over a day old (job name pattern, plain
    files only). Checked: format, lint, tests (job and notice encoding and revalidation, both notice kinds, job
    file read once and removed, cleanup keeps other names, folders and new files, option rules). Not checked: a real `/switch-compact`
    run; that the detached process survives the end of Claude Code's Bash call on Windows (the same bootstrap
    already starts the window from the skill); the message box; the window's notices on screen; the cleanup on a real temp folder. Left: an old
    `claude-switch` on `PATH` refuses `--background` (no fallback, by decision).
    Review fixes (2026-11-27): the window answers `shown:` only for errors it put on screen and `failed:` for the
    rest (its own wait ran out, closing, unreadable answer), which the background process then reports; a queued
    request carries a ticket, so after the 30-second wait it is cancelled when the window has not taken it (the
    answer says it was not opened) and otherwise the answer says the outcome is unknown and the tab may still
    open; a launcher that runs out of time keeps the job and says the handover may have started; a job over
    256 KiB is refused before starting. Tested: reply kinds, ticket, the wait's four outcomes, launcher result,
    job size.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 63 of "Reported after 0.1.0": **Settings › Appearance: flexible, customizable colours and theming, and one kind of control per choice**
    (owner, 2026-11-27, screenshot of Appearance; "more flexible, customizable color and theming"). Today the dark
    palette is chosen with swatches and a dropdown ("Neutral") side by side, the light palette with swatches and a
    segmented row (Paper, Warm, Cool, High contrast), other rows use segmented rows or switches. Pick one control per
    kind of choice across all Settings pages and menus (swatches with a name under them for palettes, segmented rows
    for two to four plain options, switches for on/off) and make toggles and selections look the same in menus.
    Customizing: own themes the user can make, name, save and switch between, with the colours that matter editable
    (window background, surfaces, text, dim text, accent, selection, and the terminal's 16 ANSI colours and its
    background and foreground), starting from any built-in palette or generated from a base colour and an accent;
    contrast checked as the user edits; import and export of a theme as a file.
    **Done.** Named palette swatches on Appearance and Terminal, a draft editor for both colour
    modes, generation from background and accent, contrast feedback, save/rename/copy, and
    versioned theme files. Short plain choices use segments; boolean menu marks for pinned/hidden
    use the Settings switch. Tests cover draft isolation, window and ANSI colours, bitmap rendering,
    pointer and keyboard selection, file round trips and migration with stale writers and unknown
    settings. Native file picker interaction and the owner's live desktop were not checked.
    **Known mixed-version limit:** If two Switch versions share a settings file, a version from
    before named themes replaces the whole `appearance` object when it saves appearance changes.
    This drops `appearance.themes`. A `darkTheme` such as `user-1` survives, but without its
    palette definition Switch falls back to a built-in.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 64 of "Reported after 0.1.0": **A scrollbar that fades, and page width options** (owner, 2026-11-27). Scrollbars show while scrolling or
    under the pointer and fade out after a moment (Windows 11 style). A page width setting for the Chat view and
    the Markdown panel: full width, or a readable column (e.g. narrow, medium, wide). **Done:** the Chat
    conversation has its own width in Settings → Sessions; the Markdown viewer keeps its existing width
    control. Both scrollbars show on movement or hover and fade, or snap away with reduced motion.
    Rendering and timing tests cover the layouts; visual inspection in a running app has not been checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 65 of "Reported after 0.1.0": **Done: Windows Terminal mouse gestures for terminal tabs and the Chat drawer.** Arrow pointer, drag to
    select, and right-click to copy and clear the selection or paste safely. A blank selection clears without
    reading or writing the clipboard (covered by a test). Unmodified clicks and drags go to
    a program that asks for mouse reports; Shift keeps the gestures local. Checked against Windows Terminal 1.25
    source and with tests for pointer choice, selection, reporting and paste safety. Native clipboard gestures
    and Claude Code's own fullscreen auto-copy were not checked interactively. Switch does not handle clipboard
    writes via OSC 52. If application-driven OSC 52 copy is wanted, the toolkit needs a bounded parser event
    for validated, decoded clipboard writes (no clipboard reads); the owner should decide when Switch may honor it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 66 of "Reported after 0.1.0": **A better design for the composer's chips** (owner, 2026-11-27): Model, Effort, Context, Compact, Clear, the
    slash menu, Attach, Terminal and Details look like the same flat button and their labels are cut ("Effort
    mediu…"). Group them by kind (state the session is in: model, effort, context; actions: compact, clear;
    panels: terminal, details), show a value as a value (an effort level as a small meter or dots, context as a
    filling bar), never cut a label, and keep the row from jumping when a value changes. Item 43 covers the values
    being stale; this is the look. **Done:** distinct state, action and panel surfaces, fixed-width values,
    effort dots and two-row layout at narrow widths. Context remains a token count: no verified limit is
    reported, so a filling bar would mislead. Owner question: should a trustworthy limit become available
    from Claude Code, should it be used for a context bar? Unknown model names that do not fit show
    "Model" rather than a cut label. Composer rendering and layout tests, workspace Clippy and tests
    passed; visual inspection in a running app has not been checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 67 of "Reported after 0.1.0": **Done: Shift+Enter starts a line in the Claude Code terminal without sending.** Switch sends `CSI 13;2u`
    for Shift+Enter alone in a tab launched as Claude Code. Shells and other programs retain classic Return
    (covered by tests). A scratch ConPTY run with Claude Code 2.1.332 showed two prompt rows with this
    sequence even without kitty negotiation. The same run showed line breaks from the Chat composer's bracketed
    paste encoding (item 46); the composer test checks that Enter waits for the echo. No prompt was submitted.
    The desktop key path, other CLI versions and other programs were not checked interactively.
    Review fix (2026-11-27): the tab's launch name alone sent `CSI 13;2u` to any program in it, such as an editor
    Claude Code opened. Now it goes on the main screen (the classic view) and on the alternate screen only while the
    cursor is in Claude Code's input box. Checked by recording Claude Code 2.1.332 with its full-screen view turned on
    for that session only (`--settings '{"tui":"fullscreen"}'`): it draws on the alternate screen, with the same
    input box, and `CSI 13;2u` started a second input line there. Not checked: a terminal editor opened with Ctrl+G
    (Claude Code offers Notepad on this computer, a window of its own, so none was opened); a program that draws such a box on the alternate screen would get
    Claude Code's Shift+Enter.
    Re-review (2026-11-27): a draft holding a rule line, the cursor on one, or a draft taller than the screen turned
    Shift+Enter into a plain Return that would submit the draft. The box's top is now the nearest rule with a `❯` row
    under it, and a draft whose top scrolled away is known by the mode line under the box ("shift+tab to cycle",
    "? for shortcuts" or "esc to interrupt"; only the first was seen in a recording).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 68 of "Reported after 0.1.0": **The `/usage` card loses the terminal's bars, and its spinner line jumps** (owner, 2026-11-27, screenshot of the
    read-only menu card for /usage). The card copies the panel's rows as plain text, so the usage bars the terminal
    draws (coloured cells or block characters) are missing; copy each cell's colours and draw the rows as the
    terminal does (or recognise the bar rows and draw a real bar with the percentage). The "* Scanning local
    sessions…" row animates in the card and jumps sideways: use item 55's fixed-width spinner slot there too, and in
    every other place that shows a copied CLI row. The card says "Choose in the terminal's menu" and "Answer this in
    the terminal" for a panel that only shows information; say "Claude Code panel" and offer Close (Esc) only. With
    the card up, the composer's notice "No quiet, empty Claude Code prompt is visible" is noise: the card already
    says what is on screen.
    Done (2026-11-27): a usage row (block characters, none at 0%, then "N% used") is drawn as a real bar in the
    theme's colours with its percentage; rows starting with a spinner glyph (in the panel card, the permission
    card's copied rows and a menu's title) keep the glyph in item 55's fixed slot; a menu without choices is a
    "Claude Code panel" card with Close (Esc), or Open terminal when its footer offers no Esc; while a menu or panel
    card is up, the composer's prompt notices are replaced by "Close Claude Code's panel above to send." (or the
    menu's own notice). Checked: unit tests over the recorded /usage rows and a scripted panel. Not checked: the
    card has not been seen in the running app; the "Scanning local sessions…" row is not recorded (its glyph is
    assumed to be one of the working line's). The card reads a panel from its own top (see DESIGN.md), so the bars
    at the top of a tall /usage panel are in it; the selected settings tab as the card's title is tested only on a
    scripted screen, since the recorded screens keep no styles.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 69 of "Reported after 0.1.0": **Syntax highlighting, wrapping and line numbers in the code viewer** (owner, 2026-11-27).
    **Done:** literal code files use extension-based `mdshared-highlight` colours adjusted for palette
    contrast, source line numbers, and boundary-aware wrapping with hanging indentation. Unknown
    languages and files above 256 KiB stay plain; a token wider than the panel splits at a character.
    Markdown stays rendered, with the existing fenced-code highlighting. Rendering, wrapping,
    contrast and language tests cover the viewer; visual inspection in a running app was not checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 71 of "Reported after 0.1.0": **Tool use pulls the eye away from Claude's text** (owner, 2026-11-27, screenshot of bordered "✓ done Read
    C:\…  53 ms" rows and "5 tool calls" boxes). **Done.** Tool rows and groups lost their box: one low line
    (22 px, 1 px apart) in the theme's muted text with the tool name no longer in the accent colour and in the UI
    face rather than mono, a faint "✓" and duration (set right after the target), a leading chevron, and a little
    air before the next answer. A failure keeps "✗ failed" in the warning colour on a soft wash of the theme's
    warning ground; a running call keeps its accent pulse. Hover, open and jump fills come from palette tokens.
    A bitmap test draws a synthetic conversation in the light and dark palettes, every built-in theme and two
    user-made themes (through the app's own theme code) and checks: no accent, no border, quieter than the answer
    text yet readable, a failure in the warning colour on its wash, and that opened rows and groups stay
    clickable. The pictures were looked at for light, dark and both user themes; nothing was seen in the
    running app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 72 of "Reported after 0.1.0": **Delete a session from its menu, and optionally the original after a copy or a handover** (owner,
    2026-11-27: "can a delete be added next to archive on context menu for sessions, and for copy and compact as an
    option?"). **Done.** **Delete session…** after Archive session… moves the transcript and its own
    `<session id>/` folder to the Recycle Bin (shell API with undo), removes the session's own marks and kept summary,
    and leaves the desktop app's records alone (the confirmation says when the desktop app may still list it).
    Disabled with the reason while running, open in a tab or pinned, and checked again when Delete is pressed
    (running scan of every account under the launch lock, the saved pin). A partial move is reported. The handover
    dialog's review step has "Delete the original session afterwards" (off each time); the copy case is a separate
    row item, **Open a copy, then delete the original…**, rather than a checkbox, because Open a copy has no dialog
    to hold one and a new dialog would slow every copy. The copy's original goes once the copy's transcript is
    written. `/switch-compact` and automatic handover have no option. Checked: core tests over temporary folders
    (what moves, the shared-junction case, linked folders, guards, partial failure, nothing else touched) with a
    folder stand-in for the Recycle Bin; window tests for the menu items, disabled states, wording, demo,
    re-checks, mark and summary cleanup, copy and in-place deletion. Not checked: the real Recycle Bin call
    (`SHFileOperationW`) has not been run by a test or by hand, and the copy-written condition assumes Claude Code
    writes the copied conversation into the new transcript with its first message (not verified on a live fork).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 73 of "Reported after 0.1.0": **Compact and open… still blocks the app while the model writes** (owner, 2026-11-27: "It still blocks the
    usage of the app. Was it not done?"; then "put it behind like I asked and have it pop up the same window when
    it finishes"). Item 61 covered `/switch-compact` and automatic handover, not the dialog. **Done.** Make
    handover closes the dialog and the worker runs behind; the same Review handover window opens by itself when
    it is written, after any modal thing closes, one at a time, ignoring keys and acting clicks for 300 ms; the
    taskbar flashes when the window is not in front. A strip between the Sessions filter chips and the list
    shows ones being written (elapsed time, spinner, Cancel), failures (reason, Retry) and reviews closed without
    acting (Review, ✕), folding above two; the details pane has the same entry, and a failure with a terminal
    shown also gets the error bar with Retry. Closing the window asks first and says a running one is canceled
    and an unopened written one is lost (previewing never saved a handover, so none is kept across a restart).
    Consent, in-place rules, the delete box (off each time the review opens) and the name are unchanged.
    Checked: tests for start, finish and auto-open, waiting for a dialog and a menu, two at once opening in turn,
    keys in flight, Cancel/Esc parking and Review, Dismiss, Cancel stopping the worker, failure and Retry through
    consent, a second ask for the same session, the close confirmation and exit cancelling, the strip's folding;
    the Sessions column drawn with the strip in each state (light and dark) and looked at. Not checked: the
    real OpenCode run, the taskbar flash and tray notice, and the timing of a real keystroke against the 300 ms
    guard, since nothing was run in the live app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 74 of "Reported after 0.1.0": **The Review handover dialog's footer buttons overflow** (owner, 2026-11-27, screenshot: Copy sticks
    out past the dialog's left edge). **Done.** The review card is up to 760 px wide (660 before), with
    Copy and Save as… in their own group on the left and Back, Cancel, In OpenCode and Open in CLI (or
    Continue here) on the right; when a card has no room for both groups, the left group folds into
    **More ▾**, a menu with Copy and Save as…. Every dialog footer now narrows its buttons toward their
    labels' width instead of running past the card's left edge (no other dialog has more than three
    buttons, which already fit). A test draws the review at 620 (narrower than the window can be),
    760, 900 and 1400 px wide at 100, 125, 150 and 200 % and checks every button is inside the card's
    padding and none overlap; another checks the narrowing. Looked at the 620, 760 and 1400 px pictures.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 75 of "Reported after 0.1.0": **The handover text editor wraps in the middle of words** (owner, 2026-11-27: "plu s", "back t o").
    **Done.** Rows break after the spaces before a word that does not fit (the spaces hang past the edge)
    and inside a word only when the word alone is longer than a row, as the Chat composer wraps. End,
    Up/Down and a click past a row's end stay on that row (before the space it broke at); Home, Right
    and selection cross soft breaks as before. Tests cover wrapping, long words, multi-byte characters,
    caret movement, selection across a soft break and reflow while typing.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 76 of "Reported after 0.1.0": **Permission prompts Chat could not match to the one pending call** (owner, 2026-11-27: a card that
    shows the prompt exactly as Claude Code draws it, so the user sees what they approve; never approve
    something the card did not show). **Done.** A subagent's prompt, the prompts of several calls of one
    message, and a prompt that does not name the pending call show as a card read from the screen alone
    (DESIGN.md, "A prompt the pending call does not cover"; `view/chat/question/prompt.rs`): every row
    from the prompt's top rule to its question, the question, the choices, Esc. Keys go only while the
    screen shows exactly those rows, question and choices; a choice needs every row to have been in view
    (a long prompt scrolls) and the card to have shown that prompt for half a second. The gate treats it
    like the pending call's own card (no drawer, "Answer Claude's request above", "Waiting for your
    approval"). Checked: recordings of Claude Code 2.1.332 (a subagent's Bash and Write prompts, the
    highlight on each kind of choice, Esc, two parallel Bash calls) as fixtures; reader tests; state
    tests on a tab gated like a real one, with the card painted (a click before the card showed the
    prompt, rows that change between the click and the key, the next prompt taking the first one's
    place, Esc, the setting off, a prompt longer than the card with the wheel and the "more" button);
    the card's picture looked at in two window sizes. Not checked: nothing was tried in the running
    app; a prompt with a diff (Edit) was not recorded, only Bash and Write; a prompt taller than the
    terminal was built by hand, not recorded. Still the terminal's: a prompt whose top is above the
    terminal's screen, a row wider than the card, and a decline with text (the comment field's drawing
    is not recorded). Fixed afterwards: the second of two prompts was not recognised when Claude Code
    left its hidden cursor on the first call's output row (found by the update check's recording, now
    the `perm_two_after` fixture); a prompt is now known by its footer being the last text on the
    screen, not by the cursor.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 77 of "Reported after 0.1.0": **A warning about denied permissions, with a way to approve** (owner, 2026-11-27: when a permission
    was denied by auto mode, by a rule or by the user's own No, show it prominently, say what and why,
    and offer what Claude Code offers). **Done.** The transcript reader carries the denial on the tool
    item (`crates/core/src/transcript/denial.rs`: kind, before-run flag, reason, the rule's source);
    tool rows say who refused; a card counts and lists the current turn's denials
    (`view/chat/question/denials.rs`); `/permissions` › Recently blocked is driven as a card of its own
    (`question/blocked.rs`); DESIGN.md, "Denied permissions", has the recorded facts and the rules.
    Checked: recordings of Claude Code 2.1.332 in scratch folders (a classifier block made with one
    added `autoMode.soft_deny` rule passed by `--settings`; the dialog with one and two blocked calls,
    Enter, Enter again, `r`, `r` again, Esc after an approval and after a retry; the transcript records
    of all three kinds); core tests on those records; reader tests on the fixtures; state tests with the
    cards painted (approve, choose another call, retry, a list that changed since it was painted, a
    mark that never shows, the setting off, Review through the slash-command path, Ask Claude to
    retry); the cards' pictures looked at. Not checked: nothing was tried in the running app; a block
    with a reason from the classifier (the recorded one gave none; the "Reason: " reading is from the
    record's fixed wording); Enter on a call marked to retry and `r` on an approved one (not offered);
    a list longer than the terminal, a call's row that wraps, and marks of two kinds at once (the
    footer's words are shown as they are); `ruleSource` values other than `flagSettings` (the names
    of the other settings files are Claude Code's documented ones); a No given with text; a denial
    inside a subagent (not counted: it is in the subagent's transcript, and only the CLI's passing
    notice under the input says so). The count stays on a line over another card that has the card's
    place (2026-11-28, `feature/redesign-fixes`). Open: a rule can only be changed in the terminal.
- (found fixed on 2026-12-06 cleanup; Chat follows `continued-in` (DESIGN.md "Tab identity and interaction checks"); recorded fork shape breaks nothing) Item 80 of "Reported after 0.1.0": **Later: `/fork` breaks Chat's continuation** (owner, 2026-11-27: "fork broke chat continuation, I
    think. not a big deal right now. note it."; screenshot). After `/fork` typed in a Claude tab,
    Claude Code goes on in the forked session (Chat shows the `/fork` row, "session waiting for a
    prompt · <title> · continued · <id>"), while Chat keeps showing the old conversation and does not
    pick up the new turns the terminal shows. Chat follows a tab to a new session after `/clear`,
    compaction and `/resume`; `/fork` probably needs the same (find the forked session's transcript
    and switch the tab to it, as for `/resume`).
    Looked into (2026-11-28). Recorded with `recorder compat`'s `fork` script (2.1.332, Haiku): the
    live record keeps the tab's session id before and after `/fork` and after the next turn; the
    tab's transcript gets the command's records, Claude Code's note about the fork (`isMeta`) and
    then the next turn; the fork is a background session (own process, `kind: bg`) whose copy names
    the tab's session in `derived-from`. Over those files (trimmed into
    `crates/core/src/transcript/fixtures/fork-2.1.332`) the reader shows the `/fork` row and the
    next turn, read in one go or as the file grew, takes the note for no prompt and no turn, shows
    the copy's task notification as no prompt, and the tab keeps its session with the copy newer
    beside it; the screen after `/fork` reads as an idle input with Send offered. So this shape
    breaks nothing in Chat. The owner's report (2026-11-27) matches another shape found in a
    transcript of that day, also 2.1.332, the same "<title> · continued · <id>" line: about 14 s
    after `/fork` (Claude Code's first request after it) the session moved to a new id, the old
    transcript ending with a `continued-in` record naming it, and the new transcript was written
    only with the next message, 13 minutes later. Chat showing the `/fork` row means it stayed on
    the old transcript, so the live record most likely did not move then; what makes Claude Code
    move (and whether its record moves) is not known. Chat now follows `continued-in` (DESIGN.md,
    "Tab identity and interaction checks"); for the recorded shape it is never written, so it
    changes nothing there. Not checked: the moving shape live, and in the app.
    `recorder compat` `fork` checks: the record stays (`session = same`), no `continued-in`, one
    background fork with the first prompt only, the next turn in the tab's transcript, an idle
    input after `/fork`. It starts a background session that has to be ended by hand
    (`claude agents`).
    Review fix (2026-11-28): once the live record names anything but the session a `continued-in`
    left (the new one, as the record catches up, or a third), the record naming the old session is
    no longer taken for the new one, so a later `/resume` of it is followed and the running-session
    guard sees it. While the record has never moved, such a return cannot be told apart.
- (found fixed on 2026-12-06 cleanup; Done note; Settings › Claude Code pages in `crates/core/src/cc_config.rs`) Item 81 of "Reported after 0.1.0": **Claude Code's /config in Settings** (owner, 2026-11-28: "expose Claude Code's advanced
    configuration like /config, in a separate page, and maybe Status, Usage, Stats"). Done on
    `feature/cc-advanced`: the entries, keys and defaults of 2.1.332 (DESIGN.md, "Claude Code's
    /config"), Settings › Claude Code › Advanced. Tested: core writes against temporary folders
    (master and sharing, nested keys and their neighbours, reset, a value changed meanwhile, a
    running Claude Code of the account, Claude Code's lock folder, a broken file), the page in the
    demo (search, change, Reset) and on a temporary folder (refused when changed meanwhile, then
    saved; read-only while the test's own process poses as a running session), and every label and
    help line fitting at 760 px, with values set and read-only, in both themes; the pictures were
    looked at. Not tried: the running app against a real account, and the recording of `/config`
    (`tools/screen-recorder/scripts/config-list.txt`, to be run by the owner with a scratch,
    signed-in config folder). Open: read-only rows are a single selected segment (the toolkit has
    no read-only or label/value row, "For the toolkit", item 4); entries Claude Code hides behind
    flags are offered all the same (the files cannot tell which flags an account has); the newer
    user-settings storage behind `storageV5` is not covered.
    Settings › Claude Code › Status is done too (DESIGN.md, the same section): tested in core on
    temporary folders (sign-in, MCP servers, memory, version folders, history counts, local days,
    models from bounded transcript tails) and in the demo (rows, the link to Usage), pictures looked
    at. Left out, as only a running Claude Code knows them (`/status` and `/stats` in a session):
    the session's model and permission mode, MCP connection status, cost and context use, and
    token totals per day or model (whole transcripts would have to be read; the design allows only
    bounded slices). Usage was not repeated: the page links to Settings › Usage.
    `tools/cli-compat.ps1` checks every key and label of the table in the installed `claude.exe`
    (`-KeysOnly`, also a warning step in the daily GitHub Actions run); tried here on 2.1.332 (all
    88 found) and on a copy of the table with a renamed key and label (both reported, exit 1).
    The owner's `config-list` recording (2026-11-28, an ordinary terminal) found 34 of 43 labels.
    The nine missing were all hidden by their show condition, none renamed: eight stay on the
    page with a help line saying when they apply (`cc_config::WHEN`), and their expectation now
    accepts "No settings match"; Auto-install IDE extension (only inside an IDE's own terminal) was
    dropped. Re-checked on that recording without recording again: 43 of 43 as expected.
    Review fixes (2026-11-28): the running check by the folder a record is in (a desktop session
    of another account), an incomplete scan and the window's own tabs refuse, a missing
    `.claude.json` is never made, a backup and a byte compare right before the rename, a lock left
    behind is taken over after a minute, a sync failure is told apart from a failed save, saves
    and reads in the background, key order kept (`preserve_order`; the usage shape probe sorts its
    members itself so its output is as before), and the `config-list` script needs the empty search
    box before each search (`need`, which ends the script in any run). Tested in core on temporary
    folders; the tab check is not (a test cannot start a tab's program) and the background save
    is tested through the page with a wait. Not re-recorded.
- (found fixed on 2026-12-06 cleanup; `scrub_old_backups`, crates/core/src/cc_config.rs:679) Review F38 (2026-12-01): `.claude.json` backups written before the scrub are scrubbed at start and
  before the next backup (`cc_config::scrub_old_backups`); tested with fake secrets. Done.

## Tried by hand on 2026-11-26 (second pass)

Driven by window messages posted to the app and screenshots (the drive script is not in the repository).

Works: typing letters and digits in a tab; Enter, Tab, Escape, Backspace, the arrows, Home, End, Delete,
Page Up, F1 and F12 arrive as the right sequences; bold, dim, italic, underline, inverse, the 16 colours,
256 colours and true colour; drag selection; the Sessions tab and back; choosing a session; search and
its clear button; the menu; Settings; Accounts (two accounts listed); New session (before the picker
was added); typing into Claude Code;
closing a running tab asks, Enter takes the primary button (Cancel), Close ends it.

The "all text is bold, dim is not dimmed" defect was not one: the test shell had `NO_COLOR=1`, so Claude
Code printed without colours.

Never tried: every shortcut with Ctrl, Shift or Alt (posted messages cannot hold a modifier), copy and
paste, the wheel with scrollback, opening an existing session, Open a copy, the Desktop warning, anything
as the second account, Windows Terminal, the desktop hand-over.

## Defects noticed

- **A flaky test:** `resume_tabs::autosave::tests::a_lost_terminal_is_identified_when_its_record_comes_and_let_go_when_its_process_ends`
  (`resume_tabs_autosave_tests.rs:1514`, a real `cmd.exe` pty) fails about one run in four, alone
  or in the whole suite (`resume_id` still `None` once the record came), on code `round3` did not
  touch (seen 2026-12-02). Not looked into.

- **Auto Handover (switch compact) in daily use (owner, 2026-12-01), three faults:**
  - It starts well before the 40% threshold and breaks ongoing work. Find what it measures
    against (the window size it assumes, the `[1m]` and configured-window cases below, the
    threshold reading) and why it does not wait for the turn and its background work to finish.
  - It often fails to hand over and leaves an empty new window. The old session is not
    deleted, which is right; find where the new session stops (never created, prompt never
    sent, transcript never appeared) and make a failure say so and return to the old tab.
  - After a handover the new session often stays locked, asking to read the handover `.md`
    (a permission prompt for the file). The handover must not need a prompt the user has to
    answer: put the summary where Claude Code reads it without asking, or allow that one file.
  - **Evidence (2026-12-01, read from the 56 handover files of 11-28 to 12-01 and the
    transcripts).** Setup: `compact.auto = {mode: automatic, percent: 40}`, `continueIn: thisTab`;
    every source ran `claude-opus-5-5` without `[1m]`, which `long_by_default`
    (auto_handover.rs:671-687) counts as 1M, so `threshold()` (:702) is 400k.
    - Early: about 50 of 56 files were written below 40% of 1M (127k to 533k; only 6 at 400k or
      more), yet the automatic path cannot fire below 400k and `due()` (:827-834) needs an ended
      turn. So either these were manual handovers (dialog, plugin skill, `compact_cli`), which the
      file does not record, or something else starts them. The owner also hands over by hand and
      those work fine, so the early starts the owner sees are automatic ones: find which path
      fires below the threshold (another window's reading, a stale usage, `compact_cli`, the
      plugin's hook), and record in the file or `marks.json` which path made each handover, with
      the context and window it used. Running work: 5
      sources went on writing after the file (8142fc20, f7c49508, 38c0b871, ae870ddb twice;
      ae870ddb's second file was written during a tool call). `due()` takes an `EndTurn` as idle
      with background shells or agents live, and `BACKGROUND_WAIT` (:33, `wait_for_background`
      :631) does not give up: after 120 s it pauses with a toast and keeps waiting (corrected
      2026-12-01). A file written during a tool call cannot come from `due()`, which needs an
      ended turn with no tool pending: another path made it.
    - Empty window: 4 confirmed sessions with only a `/clear` and no first message (a9ad9065,
      372aa96a, 88f17392, 44927957), matching the handovers of 452d4f85, 83b8289c, 3595ff5e and
      ae870ddb; two were delivered by a retry minutes later. About 16 more files have no receiver
      found (some may have gone inline, under 15k characters). Likely: after `/clear` the prompt
      step times out (`PROMPT_WAIT` 60 s, `FOLLOW_WAIT` 30 s, handover_in_place.rs:16-23, 206-209)
      and `auto_in_place_or_keep` (auto_handover.rs:1269-1284) keeps the old session but leaves
      the cleared tab empty. Fix: on any failure after `/clear`, resume the source in that tab or
      send the prompt again.
      Fable review fixes (2026-12-01, `fix/review-handover`, F7, F8, F9, F24, F28, F29): the follow
      step gets one more try too; a live record missed for a moment after `/clear` holds the job
      instead of stopping it; a job that stops after `/clear` ran or may have keeps its first message
      for the new session's message box (at once or once the tab shows it), and the user's Send of
      it finishes it as the handover (links, pin, goal, delete); "Delete the original afterwards"
      waits for the tab to show the new session. Still to record (F21, F22, not fixable without
      Claude Code): a paste of 50,000 and 100,000 units with `recorder compat long-paste` on
      2.1.332, to set `IN_PLACE_INLINE` and the echo wait from what is seen (the recorder's README
      still says 15,000); and whether a message ending in `\` is submitted or turned into a new
      line, before Chat adds a space or refuses it.
      Fable's verification of these fixes (2026-12-01, `fix/verify-flow`, V2 N1 and N3): an offered
      handover's Send, however late, deletes the original only if it is unchanged since the offer
      (the immediate delete now has the same stamp check as the delayed one); finishing an offer no
      longer overwrites another handover job of the tab.
    - Read prompt: 6 receivers waited 15 s to 101 min for the Read result, all continued in place.
      Only a new process gets `--allowedTools=Read(//c/…)` (`first_args`, compact_open.rs:87-95);
      the in-place path sends just `first_prompt` (handover_in_place.rs:188, 288) and the running
      process has no rule for the handover folder, which is outside the project. The in-place
      prompt also carries a raw `\\?\C:\…` path (`read_rule` strips it, `first_prompt`,
      compact_open.rs:118-126, does not). Fix: for in place, inline the text or copy the file
      into a folder Claude Code already allows, and strip `\\?\`.
    - Not determined: prompts are not in transcripts (waits are inferred from gaps); which
      handovers were automatic. No new screen captures exist (the newest screen report is from
      11-29); record the next failure with Report screen.

- Try the goal kept by Switch in the running app (2026-11-29, DESIGN.md "A goal kept by Switch":
  built and tested over the recorded screens and model items, the chip's pictures looked at, never
  run against Claude Code). In order: set a goal at an idle prompt (tab menu and the message box's
  menu) and see the reminder go as one message and its turn start; let two turns end and read
  "Goal · 2 of 5" on the chip and the tab's ring and tooltip; have Claude end with `GOAL STATUS: MET`,
  and with `GOAL STATUS: BLOCKED - <why>`, and check how it really writes the line (bold, a
  heading, an emoji first, something after it) against `goal::signal`; check that it does not
  end with the line just because the reminder names it; reach the limit; send a message of your own, press Stop, type in the terminal, and
  Resume; leave a question card and a permission card open over an ended turn; open a subagent's
  conversation; a background agent and a background shell still running when the turn ends (the
  ten-minute hold, and that Claude Code's own turn on their report is followed by one reminder,
  not two; a subagent still listed running after the ten minutes pauses the goal); a hidden tab;
  the terminal layout. The reminder is entered only once the input line shows it: check that
  Claude Code 2.1.332 shows the pasted line as typed text (not a paste marker) within five
  seconds, also when it wraps; and that a swallowed Enter ends in "the last reminder started no
  turn that ended" after Chat's own take-back, with the reminder back in the message box. Then the handovers: in place (the goal's section
  in the review text, the tab frozen, `/rename` first, then reminder 1 in the new session), a new
  tab, the automatic one with the context past its point ("the context is full" on the chip, then
  the handover, then the goal going on), and `/switch-compact`. Restart Switch with the tab
  restored: the goal is back paused. Not recorded and to be recorded with `recorder compat`:
  whether `/btw` writes a prompt or an `end_turn` into the main transcript (the goal must send
  nothing for it; if a side question's prompt is recorded as the user's, it pauses the goal, which
  is harmless), and whether a task notification's record is ever read as a user prompt.
  Known limits: the name dialog is one line of 420 px for up to 400 characters; the reminder
  shows as an ordinary message of yours in the conversation and in Ctrl+R; a reminder whose
  record does not read like what was sent (it should not happen for one line) leaves the goal
  waiting until Pause and Resume; a goal on a session with no other mark is never pruned from
  `marks.json` (its entry has no file path); in the demo the reminder is "sent" to the synthetic
  screen like any demo message.
- Try Resume in the desktop app as a further account (fixed 2026-11-28, review finding 5: it was real,
  `claude --desktop --resume` opens a `claude:` link that Windows hands to the first account's
  desktop app; a further account now starts its own desktop app with `--user-data-dir` and the link,
  DESIGN.md "Facts"). Read from the desktop app's files, not run: check that the session opens in the
  further account's window, both when that window is closed and when it is open.
- Try Branch from the running app (2026-11-28: `recorder compat` resumes the app's cut copies in
  print mode and in the terminal, but the app's own button, tab and mark were not used for real).
- Try subagent states with real sessions (2026-11-28; the shapes are from Claude Code 2.1.332's
  bundle and the recorded agent list, not from a recorded transcript): a background agent running,
  finished and stopped from the list, a foreground agent finished and interrupted with Esc, and a
  closed session reopened. Check that Running shows only while the list shows it, and whether an
  agent stopped from the list gets `stoppedByUser` or no mark (Claude Code's own note says a stop
  "via the UI leaves no transcript marker"; that one then reads Unknown once the list drops it).
- `agent-message` and `agent-back-busy` recorded in full on 2026-11-29 (run 20261128-213232,
  Claude Code 2.1.332: 14 of 14 and 8 of 8, including `back_closed`, `ended_transcript` and `done`;
  `agent-back-busy`'s first take timed out waiting for its `ping` and the automatic second take
  passed). Still open: whether a named agent's placeholder gives its name rather than its type
  (Chat then holds the message, as the name does not match).
- Try in the running app (built 2026-11-28; Claude Code's side is recorded by `recorder compat`,
  script `queued`): Send while a turn runs goes into Claude Code's empty input and is handed in
  mid-turn, and the message shows where the transcript has it.
- Recheck the historical Claude Code white selection bar in a real session. The app now sets both
  selection colours. If Claude Code enables mouse reporting, use Shift+drag to test the terminal's own
  selection; a plain drag goes to the program. In the 760×480 `cmd.exe` demo, the same selection tint
  covered both SGR 7 inverse spaces and ordinary blank cells.
- Insert and Shift+Insert cannot be typed (`keys::key_name` has no Insert); input-method composition
  does not work (the toolkit's host turns it off on Windows); F13 and above; Ctrl+Alt+letter on
  AltGr layouts.
- **Done: Chat shows incoming session messages, Monitor events and task notifications** as
  expandable lines, including messages from idle agents and one report per hand-back. Long
  reports mark cuts. A visible turn-starting delivery can reveal a rewind without counting as
  a prompt, but cannot hide a typed message with no linked child. Peer lines leave out artifact
  boilerplate.
  Checked against Claude Code 2.1.330 and 2.1.332 shapes and with synthetic replay; not tried live.
- **Chat takes only one pasted picture** — done, including clipboard preservation, background picture
  preparation, and draft memory limits. Queued sends keep their send mode through redraws and while
  the clipboard permit is busy; a failed worker reports errors for dropped jobs. Live verification
  still to run: paste and remove large screenshots, close a tab during handoff, check restoration
  after copying from Office, and record the two-picture `queued` script against Claude Code.
- **While a question waits, Chat shows neither the text before it nor the question** (owner,
  2026-11-29, screenshot; transcript `mdplay-fresh/d5025c07…`, lines 1337-1341). Claude Code 2.1.332
  wrote the turn's text (a review's findings) and its `AskUserQuestion` call, stamped 22:57:43 and
  22:57:50, to the transcript only when the question was answered at 22:58:55 (after queue lines of
  22:58:39). So while it waited, Chat had no text and no call: the findings stayed in the terminal
  only, and the screen's four-tab form (`☐ Pre-DSP tap ☐ ReplayGain ☐ Spectrum ☐ Frame rate ✔ Submit`)
  was shown as "Answer the permission question in the terminal" (wrong word, no card). It popped up
  as a card only when asked again.
  **Done offline on `fix/question-018`:** the screen form shows its tabs and review and can be
  answered page by page from Chat; an unreadable question form is called a question, not a
  permission question. A bounded, literal excerpt of Claude's text sits above the waiting
  card with "Not yet in transcript", and goes when the transcript shows the text. Covered by
  recorded form pages, a synthetic four-tab screen, screen-context unit tests and the
  `form-screen` / `form-screen-submit` picture test states. Live check still needed: on
  2.1.332 or later, have Claude write a short finding and then open a four-question form
  in one turn. While the transcript lags, check the finding and all tabs in Chat, answer
  through the review, and check the finding appears only once when the transcript catches up.
  Review follow-up checked status bullets, transcript matches across partial redraws, footers
  at 80 and 56 columns, and the terminal card and excerpt for an unreadable form.
  The second review also checked Esc on a wrapped single-question footer at 42 columns and
  that a remembered reply doesn't hide new text with the same opening words.
- **A further account asked at every memory write; Chat showed no card for it** (owner,
  2026-11-29) — done on `fix/account-dirs-019`: a session of a further account whose `projects`
  is a link to the first account's is started with `CLAUDE_CODE_REMOTE_MEMORY_DIR` naming the
  first account's CLI folder (DESIGN, "Memory without asking"; the owner tried the variable by
  hand, no prompt). The earlier step that added the folder to `permissions.additionalDirectories`
  did not stop the prompt and is removed; an entry it or the owner added is still in the settings
  files and is the owner's to take out. A prompt taller than a closed drawer's terminal gets rows
  once to be drawn whole, its "via a symlink" warning marked; that prompt is rebuilt from the
  owner's description (`perm_write_symlink.txt`), still unrecorded. Still to run, each needs a
  signed-in profile or an API key: `recorder compat` scripts `memory-write` (never recorded: does
  the model write the file with the Write tool at once, does the turn end at the input, is the
  file under the named folder) and `symlink-write` (does Claude Code draw the prompt whole again
  after the terminal grows, and does the terminal view's scrollback then hold the conversation
  twice?). And in the app: open a new tab, resume one and restore tabs as a further account and
  save a memory in each, no prompt; a subagent with user-scope memory in a further account now
  uses the first account's `agent-memory` folder.
- Try a long handover continued in the same tab in manual and auto mode. Check manual No before
  repaint, transcript availability while the Read is pending, and an Ink-wrapped path in a narrow
  terminal. Tests use the recorded permission layout with added continuation rows and stale wrap
  flags, but there is no live long-path recording yet.
- Try a handover rename in the running app, including the old `screen-1795900378252` case
  (`/rename toolkit` left typed) and `screen-1795902032054` (`/rename mdplay` on the input while
  a turn was working). Check a hidden tab, recent typing in both terminal layouts,
  bounded take-back, composer notices, and the warning dot clearing after the next turn even
  after the 30-second dedicated watch has stopped.
- Record /permissions › Recently blocked on a very short terminal (review F19, 2026-12-01): about
  40 columns and 5 rows, the input box under the list, so that only the footer's last row or two
  are above it ("approve · Esc to close", and marked "blocked" or "1 blocked"). Until then such a
  screen holds every key and Stop (`BlockedSeen::Cut`, branch `fix/review-drawer`); check that
  Claude Code keeps the input box under the list at that size, and what a bracketed paste does in
  the dialog.
- Owner's choice (review F42, 2026-12-01): while the keyboard is in a shell shown in Chat's drawer,
  Chat's own writes to Claude's terminal (a held draft, a goal's reminder, a rename, an in-place
  handover's `/clear`) wait until the user clicks outside the drawer, though they cannot collide
  with keys going to the shell. Letting them go (`!drawer_focus || tab.drawer_shell().is_some()`
  at `input.rs` and the three sites in `goal.rs`) would make Chat write more; left as it is.
- Record the narrow layouts of /permissions › Recently blocked in the next compatibility run
  (below about 60 columns, unrecorded so far), at least at about 40 and 26 columns, marked and
  not: the tab row cut or wrapped, the note wrapped, and the footer word-wrapped by Ink (mid-hint,
  e.g. "… · Enter to" / "approve · Esc to close"), with and without the input box below. The
  reader's rules for them (DESIGN.md, the blocked list in "Chat over the terminal") come from
  screens laid out by hand for every width from 20 to 60 columns, not from recordings. Also
  record it mid-turn with the spinner running, todos expanded and a queued message under it (what
  sits between its footer and the input box; up to eight rows are allowed), and with a call whose
  command does not fit ("This row can't be approved here", the footer without `r` and Enter).
  The states read only from the dialog's code in the 2.1.332 program need a recording too, each
  marked and not: the keys on the tab row (Up from the first call: the footer "↓ to navigate ·
  ←/→ to switch · Esc to …" and the selected tab on a colour), the footer for the moment after one
  Ctrl+C ("Press Ctrl-C again to close"), another tab (Allow) while a call is marked ("… Esc to
  approve 1 blocked"), more than ten calls or a short terminal (`↑`/`↓` in front of the first and
  last call shown, the row counting the hidden ones), a reason long enough to wrap, a command of
  more than eight lines ("… +n lines (ctrl+o to see more)"), a call whose input cannot be read
  (the line inside the preview's box), "Marks cleared: terminal shrank." over the note, the tab
  row wrapped below 80 columns, and screen-reader mode. The list's card does not read a list with
  hidden calls or a wrapped reason (it shows the read-only panel and the terminal is used): decide
  after the recording whether it should.
- In a live account with a long-context opt-in, check that a 500K configured window on a model
  whose transcript omits `[1m]` trips Auto Handover at the configured threshold, not at 190K.
  With `CLAUDE_CODE_DISABLE_1M_CONTEXT=true`, verify the same setting trips at 190K in a short
  session but still waits for 475K if the session has already passed 200K.
- **Two core tests failed for a few minutes, then passed again with nothing changed** (seen
  2026-12-02 on `round4`). `launch::desktop::tests::known_layouts_include_versioned_squirrel_…` and
  `…::native_but_unsigned_and_non_native_exes_are_refused` failed in a full run and in three runs
  of their own (`lock_dirs` of the test's folder under `%TEMP%` gave `None`), and passed five
  minutes later; opening each parent folder as `lock_dirs` does worked by then. Likely another
  program held one of those folders without sharing delete (other test runs were using `%TEMP%`
  at the time). Not looked into further: if it comes back, log which folder fails to open and
  with what error.

## Next release (after 0.1.11)

- **Chat over Claude Code's JSON mode** (owner, 2026-12-02: for the next release; default only
  once fully built). The design is docs/JSON-MODE.md (Fable, attacked by Opus, revised); its status
  line holds the owner's answers. First: Stage 0, recording the protocol through Switch's own launch,
  including whether a stream session receives messages from other sessions. Lost in Chat: only the
  direct box into a running subagent (the user asks the main agent instead). Not a memory fix
  (measured); restored tabs that start only when shown are.
  Branch `json-mode` (2026-12-02): Stage 0 recorded (a stream session does receive other sessions'
  messages; the terminal's "No" text is recorded), Stage 1 built, Stage 2 built behind the setting
  (Switch's own trust question, restored tabs that start when shown, the saved engine, cards for
  forms, subagents' and unreadable requests, "Copy protocol log"), Stage 3 built (the layout moves
  a session between the engines at rest; JSON tabs sleep and wake), Stage 4 in part (pictures,
  mode chip, rename, the picker from `init`, goals, the working line; forks and handovers into a
  new tab), the check in CI (names and eight stream recordings; not the default); rebased on
  main's typing rule (stream lines get their own wake, put off while typing); queue bubbles with
  their own Cancel and Send now; Run in background and Stop on one background shell or agent; handover in place
  and automatic handover in JSON tabs; rewind in Chat (files and conversation by Claude Code's own
  requests, recorded); next-prompt suggestions as a setting, off by default (recorded; shown, never
  sent); typing measured under a 1,000-line-a-second stream with a 5 MB line, idle and with every
  core busy: no slower than a quiet JSON tab (release, `--demo --demo-stream`). What is left is in
  docs/JSON-MODE.md, "Left after this build".
  Never tried in the running app with real Claude Code (only the demo over fake-claude, for typing).

## Reported after 0.1.15 (owner, 2026-12-04)

- **"Not opened: Could not verify that the session is closed in every account" keeps coming back**
  (owner, 2026-12-06), also when opening in the same account. Before an open, `running::scan_folders`
  reads every live process's `sessions/<pid>.json` in every account; one unreadable record makes the
  scan incomplete and `launch/history.rs` refuses. Seen: a record read half-written while Claude Code
  rewrote it (`statusUpdatedAt`); the retry gives up after 3 x 40 ms, so with several busy sessions
  this is likely the cause (not proven; `record_pid_state` returning None is the other road). Fix:
  retry for about a second, scan once more before refusing, and name the record that failed.
- **Slash commands such as `/mcp` do nothing in Chat** (owner, 2026-12-06): they are shown as text
  instead of working as they do in the terminal.
- **Manual compact and in-place compact leave the old session behind as a duplicate** (owner,
  2026-12-06), even with "delete" ticked.
  The same for handovers in general (owner, 2026-12-06): either stop handovers from leaving
  duplicate sessions, or make it easy to prune them (for example a "Clean up duplicates" action in
  the session list that shows what it would delete first).
- **Handover stopped: "Claude Code did not take /clear"** (owner, 2026-12-06, screenshot): in a Chat
  tab at 96% context, the handover summary was prepared and saved, then "Starting a fresh session"
  stopped; the composer also showed "The command did not appear on the CLI input line". A goal was
  active and a background subagent was still running, and a second "Compact and open" dialog was
  open at the same time. Find out why `/clear` was not taken (busy turn, the running subagent, the
  open dialog, or the screen check misreading the input line) and make the step wait or retry
  instead of stopping.

- **Hard to grasp for a new user, workers most of all** (owner, 2026-12-06): too many ideas at once
  (accounts, tabs, rollover, goals, Chat, side panel, MCP settings), and workers confuse even the
  owner. Workers are no longer OpenCode: Switch uses the claude-workers MCP server
  (https://github.com/Kaan88/claude-workers), where OpenCode is one engine among others (Claude CLI,
  API key, GPT); the code and UI still say "OpenCode worker" (`opencode_workers.rs`, `view/chat/side.rs`).
  Rename them to plain "workers" and add: a first-run path (sign in, one tab, rollover explained;
  workers and goals hidden until switched on); a Workers page with one row per worker showing its
  engine, the account or key it bills, model and effort, with a Test button and readable names;
  a default effort per worker, always shown; a short "How Switch works" page from Settings.
  The Settings row "Account the bridge's workers use" becomes "Account for Claude workers" and says
  that GPT, OpenCode and API-key workers ignore it. When claude-workers is not installed (or the
  OpenCode or Codex CLI a worker needs is missing), the Workers page says so and gives directions
  to install it, instead of empty rows or a failure later. The same for every outside piece Switch
  leans on: Claude Code CLI, Claude desktop app, OpenCode (tabs, handover in OpenCode, summarizer
  models), claude-workers and its engines (Codex, DeepSeek), the Switch plugin for `/switch-compact`,
  and the undocumented usage endpoint: one place (Settings or About) lists each with found / not
  found, its version, what in Switch needs it, and how to get it.
  Owner (2026-12-06): make this a welcome screen on first start (and reachable later from About):
  step 1 the essentials (Claude Code CLI found, accounts found, sign in another); step 2 optional
  extras as a checklist, each with one line on what it adds and an Install or How-to button
  (OpenCode, claude-workers, the `/switch-compact` plugin, Claude desktop); "Skip" always there,
  and features whose piece is missing stay hidden or say why instead of failing.

- **Switching a session to another account leaves a duplicate** (owner's screenshots, 2026-12-06):
  the owner moves sessions between accounts on purpose (e.g. when one runs out). Claude Code then
  asks "This session belongs to another account" and its "Copy to <account> and continue" makes a
  second session (seen: the Bones conform session and a "## Goal > ..." copy beside it), so the list
  fills with duplicates. Make the switch one step in Switch: answer that prompt with Copy (or copy
  the transcript the same way first), then treat the copy as the same session: keep its title,
  star and pin, hide or archive the original with a link to the copy, and never offer the original
  again under the old account. Check what changed that made the prompt start appearing.
- **A switch for Claude Code's background-shell reaping** (owner, 2026-12-05, urgent): Claude Code
  kills idle sessions' background commands when the machine is low on memory (seen killing a
  release watch); it is turned off only by `CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP=1` in the
  CLI's environment. Switch does not expose it. Add a setting (on by default: do not reap) that
  starts every tab with it set, and show it next to the other Claude Code settings. Until then it is
  set by hand in each account's `settings.json` `env` (2026-12-05); check that this takes effect.


- **Simple Codex and ChatGPT desktop support** (owner, 2026-12-05): a "compact and open" for them,
  beside the existing OpenCode one, rather than a full session conversion: make the handover note
  from a Claude session (as today) and open it as the first message of a new Codex CLI session or
  a new chat in the ChatGPT desktop app. Find the supported way to start each with a prompt (a
  command-line argument, a file, or the clipboard plus opening the app) and keep the note's
  transcript link usable from there. Both open with the session's working folder set (Codex started
  in that folder; for ChatGPT desktop, the folder or project its Codex/work mode uses, where it has one).

- **Claude workers show no effort level** (owner's screenshot, 2026-12-05): in the Agents panel the
  `cc-fable` and `api-haiku` rows show no effort, while `gpt-6.2-astra` shows "high". First look:
  the workers server passes `--effort` to the Claude CLI only when the job or the worker's entry in
  `workers.json` names one (`server.mjs` `claudeArgs`), and `cc-fable`, `cc-opus`, `cc-sonnet` and
  `cc-haiku` name none, so those jobs run at the CLI's default and the row has nothing to show.
  Find out whether that is the whole cause; then show the effort the job really ran at (the
  default by name when none was given), and consider a default effort per Claude worker.

- **The rollover setting is ignored** (handover-starts.log, 2026-12-04/05; owner: must not happen):
  `compact.auto.percent` is 25 in config.json, yet no rollover used it. Before 18:07 entries logged
  50% (500K), at 18:07 40%, and from 18:12 on (around the update to 0.1.16) "Claude Code's point"
  with a window of 438K or 400K for Opus 5.5 and Fable, whose window is 1M. Find why the setting is
  not read (or is overridden), why the window is taken as 400K, and log which source decided.
- **The same session rolls over again and again** (handover-starts.log): `2e3e97cf` rolled over
  automatically three times in about 8 minutes (17:56, 17:59, 18:03 on 2026-12-04), each with the
  agent's note; `f008e681` showed the handover dialog four times in 4 minutes at the same context
  (248K). Once a handover has started for a session, do not start or offer another for it; find
  why the first one was not recorded as done.
- **Chat stopped on a misread screen** (screen report 2026-12-04 16:15): "The CLI input line is not
  visibly empty", while the same report says the screen showed no prompt at all and the session
  was neither idle nor working. Tell "no input line found" from "input line not empty", and wait or
  retry instead of stopping.

- **In-place handovers leave the old session behind** (owner, 2026-12-05): after a handover that
  continues in the same tab, the old session stays in the session list (and on disk) instead of
  being deleted or hidden as handed over. Remove it, or mark it as replaced by the new one, the
  same way a handover to a new tab does; keep the transcript the handover links to readable.

- **Side panel misses background tasks** (owner's screenshot, 2026-12-04, 0.1.16): the terminal
  says "8 background tasks still running" (six workers `run` jobs, a background Bash watcher and
  more), yet the panel shows Tasks 0 and Agents 0 ("Nothing to show yet"), and only Shells 1/1.
  Seen in a session opened from a handover, where the jobs were started or re-armed after the
  restart. Pick up MCP workers jobs and every other background task the CLI counts, and show them
  in Tasks or Agents.

- **Lower default rollover point** (owner, 2026-12-04): 40% of a 1M window (about 400k tokens) is
  too late; the owner set 25% (about 250k) by hand. Make the default lower, or let it be set in
  tokens rather than a percentage, since agents in their own sessions keep the main context small.

- **Goal ignores agents' answers and pauses** (owner, 2026-12-04, happens constantly): while
  background agents run, the goal sends its 20-minute "has waited for background work" nudge; the
  session answers with `GOAL STATUS: WAITING - ...` again and again. When an agent then reports
  (or answers a message), the goal does not see it as progress, never resumes the work, and later
  pauses itself (seen: "Goal 0 of 5", "waiting for background tasks to report", then Pause, though
  the agent had answered). Find why a task notification or agent reply does not clear the waiting
  state or count as activity, why repeated WAITING ends in a pause rather than a wait for the
  report, and make the nudge name only tasks that are really still running.

- **MCP servers in Settings** (owner, 2026-12-04): a Settings page to see and edit Claude Code's
  MCP servers for every account at once. Each account keeps its own list (`mcpServers` in each
  `.claude-accounts\<name>\cli\.claude.json`, beside the default `~/.claude.json` and project
  scopes), so removing a server by hand meant running `claude mcp remove` once per folder with
  `CLAUDE_CONFIG_DIR` set. Show each server with its scope, account(s) and state (connected, failed,
  needs sign-in); remove, add and turn off per account or for all; offer `alwaysLoad: false` per
  server (its tools then load only when needed: tool search); list claude.ai connectors read-only
  with where to turn them off. Write through `claude mcp` where it can, not by editing the files.
  Also a switch per account and per tab, "Artifacts tools in this tab": off starts the tab without
  the claude-artifacts connector. Measured 2026-12-04 (2.1.336, Haiku, logged requests): 7 of its
  tools always load in full, about 4,600 tokens a request, forced by the server itself, so
  `ENABLE_TOOL_SEARCH` does not defer them (the other 34 are already names only). Off loses
  artifact publishing in that tab; find the narrowest supported way (`--disallowedTools` for those
  tools, or the connector setting) and check it with one logged run.

- **No artifacts in JSON tabs** (owner, 2026-12-04): a logged request of each mode (2.1.336, Haiku,
  this PC) showed the terminal with the claude-artifacts tools loaded in full and JSON mode
  (`-p` stream-json) with none of them, not even deferred, so a JSON tab cannot publish an
  artifact. Find why (claude.ai connectors or that server not started for `-p`; the binary has
  `ENABLE_CLAUDEAI_MCP_SERVERS`) and make JSON tabs get the same MCP servers as a terminal tab, or
  say so in Chat. The logged requests are in the session's scratchpad (`reqdiff`), private.

- **Fable review before tagging 0.1.16** (owner, 2026-12-04: later): one review of
  `ae42cab3..main` aimed at what no Fable review saw: the fix commits made after the first reviews
  of fu-updates, fu-json, fu-chat, s-handover and s-chat (the folder link's "explore" verb among
  them), the row menu's account and highlight fix (6ddc9fb2), the queue hint's `dim_input` change
  on compat-336, live-checks (`limit::TEXT`, `redact.py`, tests), the recorder lock file, the
  orphan test's wait, and the version commit and changelog. Then check CI on the version commit
  (the watch was lost with the session) and tag `v0.1.16`. A local build is at
  `D:\cs-target\exe-0.1.16\claude-switch.exe`.

- **Copy buttons gone, and copying rich text gives plain text** (owner's screenshot, 2026-12-04, a
  Chat answer with a bulleted list and bold labels): no copy button shows on the message, and
  selecting the text and copying it puts plain text on the clipboard (no Markdown, no rich
  format). Find whether the message's copy button stopped drawing (hover, the answer's layout,
  JSON vs terminal tab) and give a selection copy the Markdown, or HTML beside plain text, so
  lists and bold survive a paste.
- **Summarize for search by meaning should run in the background** (owner's screenshot,
  2026-12-04): the "Asking the model..." dialog stays over the window while the summaries are made
  (OpenCode deepseek-flash here). Run it as a background job with progress in a status line or the
  panel and its own Cancel, so the dialog can go. Its text is also cut off: it says "Waiting for
  <model>. The window stays usable; Cancel stops it." (`session_panel.rs:226`) but ends in "Cancel
  st..." at that width; wrap it or shorten it.

## Reported after 0.1.11 (owner, 2026-12-01; what is left: the items done on `fixes-0112` are under "Completed follow-ups")

- **Mirror the update files to the owner's Forgejo** (owner, 2026-12-02). Built on
  `startup-update`: `tools/forgejo-mirror/mirror.yml` (a Forgejo Actions workflow: every 15 minutes
  and by hand, both files from GitHub's newest release, each checked as Switch reads it (16 KiB;
  `claude-code-ok.txt` with at least one version that counts, every `ok:`/`withdrawn:` a version;
  `hub.txt` with `app: claude-switch` and a `version:`), committed only when changed, with the
  workflow's own token, which needs write access to the code, or a `MIRROR_TOKEN` with
  `write:repository`) and its README. Set up by the owner on 2026-12-02: `kaan/claude-switch-updates`
  on git.kweb.ovh, runner label `ubuntu-latest` (the workflow's `runs-on:` now says so), first run
  passed and mirrored `hub.txt`. Switch's address: `https://git.kweb.ovh/kaan/claude-switch-updates/raw/branch/main/`
  (tested: accepted with its trailing slash, the file read beside it). The step's script runs in
  the recorder's tests against a local source and a local bare remote. Left: `claude-code-ok.txt`
  appears there once the check has passed a version (no API credit yet).

## Later (the owner's list)

- **Drop Chat over the terminal once JSON mode proves stable (owner, 2026-12-02):** when JSON
  mode has run as the default without trouble, remove Chat for terminal tabs (screen reading, typed
  commands, the terminal-side queue and cards) and keep Chat only on JSON tabs; terminal tabs stay
  plain terminals. It is the hardest part of the app to keep working across Claude Code versions.
  **Not before JSON mode supports the CLI's MCP tasks as well as the terminal does** (owner,
  2026-12-02): that support is why the app was started, so Chat over the terminal stays until JSON
  tabs can do the same. JSON Chat warns once for tools with recorded MCP tasks and offers a
  terminal switch. A live MCP launch in JSON mode retires that warning for the observed version.

- **Left from the publishing review (2026-12-02, nits):** delete our own pending asset whatever its
  state after a failed upload (`publish-claude-code-ok.ps1:148`); compare reservation ages with the
  API response's `Date` header instead of the local clock; the withdrawals workflow's main-only guard
  only stops an accidental dispatch.

- **Left from the effort-queue review (2026-12-02, nits):** with [Effort, restored draft, message]
  the restored draft pops into the box while the effort runs and the message then waits until the box
  is cleared or sent; the Restore pop does not check `recall.waiting()` (a late page load can preview
  over a just-restored draft); no test for a typed command with only restored drafts waiting.

- **Left from the round 3 review (2026-12-02, nits):** the model chip's banner is keyed by
  transcript generation, so after `/clear` the old banner is not read again (DESIGN says it is);
  a message queued into a reminder's turn that ends BLOCKED may be released before the screen settles,
  so one extra reminder can follow (settle with a compat recording); 33 or more never-recorded
  queued entries leave the dropped-entry window open until a later one pairs; `observe_cli` parses
  the banner every frame while no model is known; end the recording steps' process tree before the
  scrub so no writer appends after it.

- Render emphasis/lists in sent messages safely (path/glob characters, `*` lists).

- **Jump lines for the user's own messages in Chat** (owner, 2026-12-02: "chatgpt like lines to
  quickly go back to my replies"). As in ChatGPT: a column of short horizontal marks at Chat's right
  edge, one per prompt the user sent, placed by position in the conversation; the one in view is
  highlighted, hovering shows the prompt's first line, a click scrolls to it. Works with history paged
  in later (marks for unloaded prompts load on click), hides when the conversation fits the view.

- **Maybe: a Linux port** (owner, 2026-12-01: a maybe, not planned). Checked 2026-12-01: the
  toolkit at f70174e has a Unix pty (`mdshared-pty/src/unix.rs`), winit with Wayland and X11,
  fontconfig and an AppImage updater (its README: Linux on `feat/linux`, "to become `main`", so
  ask how far that is at the pin). `claude-switch-core` already type-checks for
  `x86_64-unknown-linux-gnu` (two unused-function warnings). The app crate could not be checked
  from Windows (fontique needs a Linux sysroot; no WSL here): first step a Linux CI job running
  `cargo check` for the full error list. Work in the app crate (14 files touch `windows_sys`):
  easy: paths, local clock, archive report, CLI args; medium: running-session detection (`/proc`),
  the handover pipe (Unix socket), the usage fetch (off WinHTTP); desktop-dependent: clipboard
  pictures and files (Wayland and X11, about 900 lines today), tray (none on plain GNOME); drop:
  everything for the desktop app (no Linux build) and most of the idle tab memory trim. Then
  the send gate and screen recordings again against Claude Code in a Linux terminal, on a real
  Linux machine. Estimate: about 12 to 20 agent hours (implement and review; the Waiting state,
  1,200 lines over 20 files, took about one hour with five review rounds), about 4 to 6 hours
  of wall clock with 3 to 4 workers in parallel, plus live checks on Linux that need the owner
  or a Linux machine; the CI error list can move this either way.
  With it: **carry a session between Windows and Linux** (owner, 2026-12-01: moves sessions
  between the two by hand today). Like the carry to another account: copy the transcript with its
  `subagents/` (agents and workflow runs), rename the project folder for the other side's cwd, and
  rewrite `cwd` and paths by a mapping set once (for example `C:\Users\kaank\Desktop` =
  `/home/kaan/Desktop`); then resume it there. One owner at a time: a live shared session folder
  between the two is not an option (project slugs differ, pid files mean nothing across machines,
  shared folders miss change events and locks, and the sign-in would be shared; `share.rs`
  already refuses a network share).

- **Agent effort levels: a test and a look** (owner, 2026-12-01: later). Shipped in 0.1.11 without
  either: a test that the card takes `effort` from an agent's assistant records (`decode.rs`
  `agent_line`) and that a workflow row reads it from the head of each agent file once
  (`workflow.rs` `first_effort`); and a look in the running app at a card and an expanded row.
- **A workflow run with no end counts as running for ever** (Opus review of the rows, left for the
  owner). A run whose session crashed before the end notice keeps `workflow_running` true, so goal
  reminders and handovers wait on it, as the MCP rule in DESIGN.md does today. Possible fix: a run
  whose journal has not changed for about two minutes counts as over.
- **Waiting state and workflow rows, unseen live** (0.1.11): checked by tests and screenshots only.

- **Settings as in-window pages, then the toolkit's theme cards** (owner, 2026-12-01: later). The
  palette picker in Settings › Appearance (`dialogs/settings/tiles.rs`) stays hand-drawn: the toolkit
  (f70174e) draws theme cards only on an inline form, and a dialog form shows that row as segments.
  Swapping one page would lose the Close button (the rail's Tab ring), the card Peek and the cross-fade
  use, the 34 px rows the terminal cards' spacers rely on, and five cards per line. The way is to make
  every Settings page inline (new rail, Tab and Escape, sizes, fit tests), then use
  `settings::Form::inline` with `show_as_theme_cards`; the terminal cards stay custom.

- **Rollover: the agent chooses the moment** (owner, 2026-12-01; designed and reviewed by Fable;
  steps 2 to 4 built on `feature/rollover`, see "Built" below). Replaces the fixed Auto Handover trigger: the agent ends its turn with a marker at a
  natural break and Switch rolls over then, with the agent's own note on top. The aim is that no
  work is lost in the first place.
  - **Name: Rollover** (owner): "handover" suggests passing the work to someone else, but the same
    agent carries on in a fresh session. User-facing texts become "Rollover", "Auto rollover",
    "rollover note"; internal names (`handover_in_place.rs` etc.) are renamed later, apart from the
    redesign. Not "Checkpoint" (Claude Code uses it for rewind), not "Compact" (`/compact`).
  - **What the code does today** (Fable's review, checked): `due()` fires only on an ended turn with
    no tool pending (`auto_handover.rs` `due`, `read`), and background work never ages out
    (`wait_for_background`: after 120 s it pauses with a toast and keeps waiting). The real
    unprotected case is a turn that never ends: nothing rolls over during it. The
    `switch-compact` skill has `disable-model-invocation: true`, so the model cannot start it, but
    Chat's Compact chip sends it by default; only the automatic path is logged. Switch has no hooks
    and no `--append-system-prompt` today (DESIGN.md promises "no plugin hook"; `goal.rs` "never a
    hook"); the only launch seam is `termapp.rs` (`auto_handover_env`).
  - **Window, around the user's threshold** (owner): opens at 90% of it (360k for 400k); a marker
    before that is ignored. At or above 100% an ended turn rolls over without a marker, as today
    (otherwise a goal run stalls: the goal stops nudging at the threshold). The marker only brings
    the rollover forward inside 90 to 100%. Forced point for a turn that does not end: the lower of
    110% of the threshold and the window minus about 40k (the 200k default threshold is 95% of the
    window, so 110% would be past it); the band collapses when it has no room. The force stops the
    turn through the hook (not Esc, which kills a tool in flight) and never answers a permission
    prompt.
  - **Signal from Switch:** a model cannot see its token count. A static rule in the system prompt
    (keeps the cached prefix), numbers only in the hook's line: "context at 37%, rollover window
    open, hard limit 44%", once at 90% and once at 100%. The hook stays silent inside subagents.
    The 5 s watcher writes a small per-session state file and the hook prints and consumes it
    (`claude-switch.exe` is windowed and awkward to pipe). Tabs started before this keep the old
    rule, so both paths live side by side.
  - **Marker:** a plain ASCII line (models may rewrite `⟦ ⟧`), parsed by the goal's status-line
    parser (`goal::signal`: literal line, top-level paragraph, not code or quote). It goes last, so
    the goal reads no status and the carried goal continues; never together with MET or BLOCKED.
    Accepted only from the latest ended turn of the main transcript, past the attach floor, inside
    the window, once per session; stripped from the note. "Marker seen" holds the goal at once (the
    goal polls at 1 s, the watcher at 5 s; otherwise the goal's nudge goes first). No marker in a
    message that asks the user something.
  - **The agent's note, on top of the generated part** (owner): the agent's last message above the
    marker (not a file: a write outside the project brings back the permission lock), labelled
    "the previous session's own note, unverified", capped at about 8k characters so the whole
    rollover stays an inline paste (`IN_PLACE_INLINE`). At or above 100% without a marker, a Stop
    hook asks once for the note. Without a note, no automatic continue.
  - **Resume** (owner: yes, and the agent says what remains): the rollover text is already the new
    session's first message; one closing line tells it to check the state (git status, re-read)
    and then continue with the note's next step.
  - **Guards:** never roll over with background agents, shells or MCP jobs running; at the force,
    stop the turn, pause and tell the user, as today (reuse `goal_background`,
    `wait_for_background`). Loop guard: ignore the marker until the new session has grown by a set
    amount; after two rollovers in a chain within about 30 minutes, fall back to Ask first. Several
    tabs: the in-place queue is ordered by headroom. Typing and open prompts are covered by the
    existing checks (basis, `BOX_BUSY`, `held()`, `auto_blocked`).
  - **Optimizations:** cache the per-part summaries from the moment the window opens, so only the
    tail is summarized at the marker. Later, the summarizer may skip what the note covers.
  - **Order:** (1) log every path (automatic, chip/skill, dialog, CLI) with context, window and
    threshold; that may explain the early starts by itself. (2) The decision as one pure function in
    `crates/core` (like `goal::decide`), `due()` calling it with no change in behaviour; tests first
    (band table with the 200k clamp, parser cases, ended turn at 100% without marker, marker below
    90% ignored, loop guard). (3) Without hooks: at the trigger, ask the agent once for its note
    through the goal's send path, wait for that turn, then roll over with the capped note. (4) Hook
    and system prompt at the launch seam: window, nudge, Stop-hook ask, forced stop; update
    DESIGN.md. Behind a setting `fixed | agent` under `compact.auto`, removed after a week of clean
    logs. All of `handover_in_place`, the background gate, Ask first and the skill stay; only
    `due()`'s fixed rule goes.
  - **Not checked:** any of Claude Code's hook behaviour (whether `--settings` takes hooks, whether
    hooks fire in subagents, `continue:false` on PostToolUse); record it first.
    Recorded 2026-12-01 with 2.1.333 in `claude -p` (DESIGN.md, "Rollover"): `--settings` hooks run in
    shell and exec form, `additionalContext` reaches the model, the Stop hook's block made the agent
    write its note and the marker, and `continue: false` stops the turn after the tool's result
    (an `attachment` `hook_stopped_continuation`, no Stop hook after it). Subagents and `agent_id`:
    from the docs only.
  - **Built** (`feature/rollover`, 2026-12-01): step 2 (`rollover::decide` in the core, `due()` on it
    in the fixed mode), step 3 (setting `compact.auto.trigger` `fixed | agent`, Settings › Handovers ›
    Rollover moment, default fixed; the ask through the goal's send, the capped note on top, the
    closing line, the goal held, the loop guard) and step 4 (hooks file and rule at the launch seam,
    the window/threshold line, the Stop-hook ask, the force; the reader takes a hook's stop as the
    turn's end). Left, and why: not tried in the running app or in an interactive Claude tab (whether
    an interactive session asks to trust `--settings` hooks, how Chat shows the hook line and the
    stop, a real rollover end to end; to be recorded); hooks inside a subagent not recorded; a goal
    whose turn the force stopped may pause on "no turn end on record" (the goal reads only
    `end_turn`); the per-part summary cache (Optimizations), the headroom order of several tabs'
    rollovers were not built; the user-facing rename of the other
    "handover" texts is left for later, as decided; the setting is to be removed after a week of
    clean logs.
  - **Fable review of 2026-12-01, fixed** (`fix/review-rollover`): the ask is followed to its Enter
    and reports to no goal (F1, F2); no force while the note is asked for or written, and a force
    no tool call took is taken back at the turn's end (F3); a summary made again counts once in the
    loop guard (F4); an ask that cannot go gives way after 2 minutes and hidden tabs are looked at
    (F5); the Stop hook's answer is the one after its feedback (F18); a stale note is dropped (F62);
    the goal holds only on a marker the watcher takes, and the window's line waits for growth
    (F63); the ask and the force only where the rollover runs by itself (F65); stale hints are
    removed and leftovers pruned (F67); the start log gives the deciding sample and logs the dialog
    at Make (F25). **Open:** whether a collapsed band (the 200K default, force at the threshold)
    should force at all is the owner's call (F3); from which Claude Code version hooks in exec
    form are read, to gate them (F64), and the record order when a hook stops one of two parallel
    tool calls (F66), need a recording. The ask's withdrawal notices now say "Switch's message
    not sent" (`fix/review-goal`).
    F3's open point, decided (owner, 2026-12-01; `fix/rollover-small-window`): where the band has
    no room (200K windows) the tab runs the fixed rule with no hooks' hints or force, told once per
    tab, and the setting says the agent mode needs a 1M-context model.
  - **Fable's verification of these fixes, fixed** (`fix/verify-flow`, V1 N1-N5): no runs of spaces
    in the force and small-window notices; a Stop hook's feedback as the transcript's last word
    holds the rollover for 10 minutes at most; a force taken back, and the hook's ask once its note
    was taken, are free again for a session that goes on; a dropped note takes back an ask still
    waiting for its echo; the small-window notice stays told across a sleeping tab's wake. Left: the
    residual double ask when the hook's answer is not recognised belongs with the F64/F66 recording.
    Round 2 (`fix/verify-round3`): that unrecognised answer now lets the hook's ask go (V1-N3); a
    new chat read late counts its session from 0 (V2-N2); an offer sent after the original changed
    is an ordinary message, no link, pin or goal moved (W1-N1); sleeping's refused Ctrl+U is retried
    (W2-N1); a balloon queued behind a stuck one wakes the app (R2-N1). Needs a recording: W2-N2
    (`/exit` with Claude Code's suggestion list under it, run against `exit_enter`/`exit_take_back`).
    Round 3 (`fix/verify-round4`): a new chat that `/resume`d an old session before its first
    verified read counts it from its last record stamped before the launch, not from 0 (R3-N1); the
    drawer is sized against a fixed notice allowance, so a notice never resizes the terminal (R3-N2).
  - **Fable review of 2026-12-01, goal fixes** (`fix/review-goal`): a cleared goal's notice sent
    alone is staged as Switch's own paste, like the rollover's ask (a failed echo is taken back, a
    new goal cancels it; F10), re-checked after the pump and never left as a held queue (F30), held
    by a handover being written or due (F32), and watched only while it may still go alone (F31);
    shells an earlier process launched no longer hold reminders or the tab's memory (F17); records
    written during a reminder's echo are read before its Enter instead of pausing the goal (F33).
    Verification V2-N2 (`fix/verify-flow`): a process keeps the first point it attached to a session
    at (its launch, or before a `/resume` away and back), so a shell it still runs is not read as a
    gone process's. Unproven still: that Claude Code keeps a background shell across `/resume`.
    No test for F30 (no seam to inject output between the checks and the pump). **Open:** F20 (a
    message taken back while its Enter is still on its way) needs a recording of what the
    transcript holds after an interrupt before any answer, to know which record proves the message
    went.

- **CPU and memory against the Claude desktop app** (owner, 2026-11-28). Measured once: Switch
  ~275 MB private in one process against the desktop app's ~1.8 GB in 13 (Claude Code's own
  processes not counted: the same CLI on both sides, ~600-950 MB each). CPU was not comparable:
  Switch drew a live turn (25.6 % of one core over 30 s) while the desktop app was idle (1.2 %), and
  Switch averaged ~6 % of a core over a day. Measure both in the same states (same session idle, a
  turn streaming, minimised) and profile Switch's redraws: a whole-window repaint per animation tick
  (spinner, working line) is the likely cost.
- **Memory of Claude tabs** (owner, 2026-11-28: ideas 1 to 4; not a Chat without a terminal). Every
  Claude tab keeps its own Claude Code process: 680-950 MB each on 2026-11-28 (six tabs ~4.9 GB),
  growing with the session, plus 65-140 MB of what it starts (MCP servers such as `node` and
  `sprawl`, shells). One process cannot serve several tabs: an interactive Claude Code is one session
  per process, as are its background sessions and the desktop app's sessions. In order of worth:
  1. **Sleep idle tabs.** A tab idle for a while (setting, off by default) with nothing running (no
     turn, background agent or shell, queued message or pending question) ends its process and
     resumes with `--resume` when the tab is shown or a message is sent. The tab and transcript
     stay; Claude Code's in-memory state goes, so background work blocks sleeping.
  2. **Trim idle tabs' memory first.** Ask Windows to page out an idle tab's process (empty its
     working set): physical RAM comes back at once, the process keeps running and pages back in when
     used. Cheap and low-risk; commit is not lowered. A good first step before sleeping.
  3. **Restart long-lived tabs.** The same end-and-resume as 1, triggered by size: an idle tab whose
     process has grown past a limit comes back smaller.
  4. **Share MCP servers between tabs.** Each tab starts its own; run a server once and connect the
     tabs over HTTP where the server supports it (~65 MB a tab here).
  - Ideas 2 and 1 built 2026-12-01 on `feature/tab-memory-1201`, be8cb30 (DESIGN.md, "Idle tabs and
    memory"; owner, 2026-12-01: "memory usage is too high with 4-5 tabs open"). Trimming is on by
    default after 5 minutes idle; sleeping is a setting, off by default. Checked by tests against the
    gate with recorded screens, a stand-in process for the wake, a real process tree for the trim, and
    a measurement (a Node process holding 600 MB: 650 MB working set before, under 1 MB after). Not
    seen in the running app: to try with real tabs (Task Manager before and after, a sleeping tab shown
    again with a draft in its box). Ideas 3 and 4 are left.
  - Verification of 2026-12-01, group V3, fixed on `fix/verify-tabs`: sleeping's `/exit` and Enter go
    through the gate's write, read just before each, and give up (awake) otherwise (N1); no "Start
    fresh", which only repeated "Try again" (N2); "Close tab" asks as any close (N3); a fork recorded
    while the tab was hidden is followed (N4); `/model`, `/effort`, `/add-dir` hold sleep (F23).
    Not tried on a live Claude Code: that its slash menu leaves `/exit` readable as exactly that.
  - Measured 2026-12-02 (Claude Code 2.1.333, Haiku, one short turn then idle; n=1 per mode): an
    interactive session's tree has about 630 MB private, a stream-json one about the same (620-640
    MB); working set about 30-40 MB lower in JSON mode. So JSON mode (docs/JSON-MODE.md) is not a
    memory fix. The owner's five live sessions held about 4.1 GB private (about 820 MB each, before
    their node and MCP children); claude-switch.exe itself about 375 MB private. What moves the
    total: fewer live processes (sleeping, and JSON-MODE.md's restored tabs that start only when
    shown) and idea 4 (an MCP server per tab is 60-70 MB). Long-session growth was not measured.
- **Question previews and tabbed forms in Chat's card** (owner, 2026-11-28; after the queue job and the
  command-output renderer). Claude Code's question tool can give each option a `preview` (monospace
  text: mock-ups, code, layouts); the terminal shows the options on the left and the highlighted
  option's preview in a box on the right. Chat's card squeezes each preview into the option's row, so
  boxes break and lines run together. Read the previews from the question call's input in the
  transcript (not the screen), draw the preview of the option under the pointer or keyboard with the
  terminal grid renderer (font, cell grid, theme colours), beside the list, or under it in a narrow
  window. A form with several questions (tabs such as "History box · What to tell · PR #7 · Submit")
  currently falls back to "Choose in Claude Code's menu above"; show its tabs in the card so it can
  be answered in Chat, with the Submit step. Check with a compat script that asks a question with
  previews and one with several questions.
  - Previews built 2026-11-28 on `feature/question-previews` (DESIGN.md, "Previews"). Seen only in
    the picture test (`chat_shots` states `preview`, `preview-hover`, `preview-screen`: wide and
    narrow, 100 % and 150 %, both themes) and unit tests over screens recorded from 2.1.332 on
    2026-11-28 (`fixtures/preview_*`; the first recording found the reader did not see such a
    question at all, fixed the same day, 18 of 18 states read as expected offline). Whether the
    transcript holds the call while the question waits is racy (once yes, once no): to record
    again with `preview` and `preview-form`, several times, and to try in the running app both
    ways (the card with its previews, and the screen's card). Not built: notes (`n`). "Chat about this" one Down below
    the last option recorded 2026-11-28 (`preview` state `chat_about`, fixture `preview_chat`).
  - Form tabs and the Submit step built 2026-11-28 on the same branch (DESIGN.md, "Forms"), for
    the card built from the transcript's call. Seen in `chat_shots` states `form-tabs` and
    `form-submit` (same sizes and themes) and unit tests; the keys to Claude Code's form are the
    ones already tested over recorded screens. **Screen tabs and Submit also done** on
    `fix/question-018`: while the call is missing, tabs reflect what the terminal shows and the
    screen card follows the active page to the review. Other tabs are indicators, not shortcuts
    to unseen pages. Tested over the existing `preview_form_*` / `form_*` recordings (no recorder
    run needed for the offline coverage); see the live check above.
- **Workers tab**: built 2026-11-28 on branch `feature/workers-tab` (DESIGN.md, "The Workers tab").
  Seen only in the picture test `workers_tab_shots` (made-up jobs, both themes, wide and 760×480)
  and unit tests; never in the running app against the real folder. To try: the first scan of a
  folder with many job files (it parses each state file once), a job's output while it runs, and
  Cancel on a real running job (the unit test ends a process tree it started itself). Not built: a
  way to cancel a queued job (only the bridge can), copying the output, the job's reply.
- A real hand-over out of Desktop (make it let go of a session). No supported way is known.
- The account selector's drop-down shows each account's colour dot before its name, as the selector
  itself does (owner, 2026-11-28). Blocked on the toolkit: drop-down items cannot carry a colour
  swatch ("For the toolkit", item 1).
- Font-family settings, tab reordering, restoring tabs. Done 2026-11-28, not yet tried in the
  running app (only tests and pictures): search in the scrollback (DESIGN.md, "Find in a terminal";
  with mouse selection and the menu in its box, whole words and regular expressions) and splits
  (DESIGN.md, "Panes"; not there yet: splits shown in Chat's layout, below). Panes come back with
  reopened tabs; a drag selects within its own pane; closing the tab's own pane under others asks
  to close the tab (2026-11-28). No keys to split or move between panes: the owner wants no new
  shortcuts (2026-11-28); the tab's menu and the palette (Split right/down, Close pane, Next pane)
  stay the way.
- **Split panes in Chat's layout** (designed 2026-11-28; built 2026-12-01 on `feature/chat-panes`,
  DESIGN.md "Panes in Chat"). The drawer of a split tab has a switcher, "Claude · tiles · server",
  and shows one pane at a time; keys, paste, the mouse and find go to it; Claude Code's questions,
  permissions, menus, Stop and Press Enter bring Claude's terminal back and let go of the keyboard.
  The two blockers: (1) no reflow at pin 4969c96, so a shell is never resized to the drawer, which
  is a window on it that follows the cursor and scrolls sideways (Shift+wheel); (2) tests against
  the recorded screens (`drawer_panes/tests.rs`) came first, and the send gate's own tests are
  unchanged. Not checked: a real shell and Claude Code on a screen (only tests and the screenshot
  states `panes`, `panes-shell`, `panes-asking`); a sideways drag-select past the drawer's edge does
  not scroll the view.
- **"Waiting" agent state** (owner, 2026-12-01; built on `feat/agent-waiting`; DESIGN.md "Subagent
  states"). An agent that stopped with background work of its own still running was shown Finished
  (its own transcript ends with `end_turn`). Now its "is waiting on its own background work" notice
  (matched by summary or by note, all three record shapes) is kept by task id and ordered by position
  in the file, never by time; the card says **Waiting** with a half-filled mark, sorts and counts with
  the running, can be messaged like one, and turns Unknown ("Claude Code exited while it waited on
  its own background work") once the tab's process is gone. Without a notice, open launches in the
  agent's own `agent-<id>.jsonl` after its final answer mean the same. Tested from fixtures cut out
  of recorded 2.1.332 transcripts (`transcript/fixtures/waiting-2.1.332`). Not seen in the running
  app. Left: the goal, handover and send gates do not count a waiting agent (watch.rs holds for the
  notice); a duplicate notice written after the real end reopens the agent by the
  position rule (the owner's decision), except after a TaskStop: a notice queued before a stop is
  written after its result in 2 recorded agents, and it reopens nothing unless a SendMessage to the
  agent lies between the stop and the notice. Claude Code 2.1.332 also writes the sidecar's
  `finished: true` when an agent starts waiting, so the own-file fallback only helps agents with no
  sidecar end.
- **Ultracode workflow rows** (owner, 2026-12-01; built on `feat/workflow-rows`, on top of the Waiting
  branch; DESIGN.md "Workflow runs"). One expandable row per run in the Agents page and Chat's panel:
  name, description, state, time, phase counts; expanded, the phases with each agent's label, model,
  state (from the journal) and last tool (running ones, expanded rows only); a click opens the agent's
  transcript (`Reader::open` now takes `subagents/workflows/wf_*/` for an agent's). Resumed runs
  (`resumeFromRunId`) keep their run id and folder on all 51 recorded calls, so they are one row. Tested
  over fixtures shaped from recorded runs and, by hand (`CS_WORKFLOW_SCRIPTS=<projects folder>`,
  `--ignored every_recorded`), over all 169 scripts and the 212 run folders in this account's projects folder; pictures
  `workflow_shots`. Not seen in the running app against a live run. Left: no separate workflow page, no
  result head per agent, and the log lines and phases without agents are not on disk. Touches the Waiting
  branch only where it must: the Reader's `is_agent` check and `open_subagent`, which now also know a
  workflow's agents; its Waiting rule is reused, not changed.
- Verify actual Claude Code image attachment via Alt+V and pasted paths in a real CLI session.

## For the toolkit (what the app's authors had to work around)

1. Drop-down and menu items cannot carry a colour swatch.
2. No plain push button or icon button outside dialogs.
3. No search box (a field with a leading icon and a clear button).
4. No badge; no label/value grid.
5. `fmt` has no relative time ("3 h ago") and no local time-zone offset.
6. No model for a simple confirm or text-prompt dialog.
7. `InfoBar::hit` and `parts` need a `Painter`.
8. `chrome::draw_tab`: its y is fixed to the title row; the icon cannot be changed; no tab without a
   close button; its fill is `pal.bar`, so the app supplies a per-tab palette for the active terminal.
9. `mdshared_pty::Command` has no getters besides `program()`.
10. `keys::KeyName` has no `Insert` and nothing beyond F12, though `mdshared_term::input::Key` has.
11. `host::App::raw` takes a winit type that is not re-exported.
12. `mdshared_term::Screen` has no way to add a local line (the end-of-program notice).
13. `Event::Wheel` gives pixels, not lines; Shift+wheel arrives as `dx`.
14. `termview::draw::look` replaces a selected cell's background after `Scheme::cell_colors` resolves
    defaults and swaps inverse colours. Inverse/default blanks therefore cannot produce a white app
    selection by themselves. However, with `selection_text: None`, explicit backgrounds and inverse
    glyphs can lose contrast against the replacement fill; a full-block glyph can even cover that fill.
    The app supplies a contrasting selection foreground as well as a background in every scheme.
    The focused block cursor still paints above the selection in its own cell.
17. `settings::pages::Form` has no colour rows or configurable card style. Use the grouped, scrolling
    `settings::Form` with its category rail, native colour rows and animated controls instead.
18. The grouped form's style controls its card, not its internal dropdown menus or colour-picker
    flyouts. The app styles its own menus through `menu::Look`; those internal popups keep the
    toolkit's look.
19. `richtext` draws externally shaped text but does not parse Markdown or manage selection.
    The session pane supplies a small Markdown parser and uses Parley's selection geometry for
    mixed-font text.
20. No safe clipboard-image getter in the toolkit or std. Paste picture as file is not offered;
    Claude Code can read the clipboard via its own Alt+V key.
21. `host::Event` has no file-drop event with positions or file batches. The raw winit hook supplies
    file paths to the active terminal tab, with a short coalescing delay for multiple files.

22. No list widget with virtual rows, hover and selection for app data: the Workers tab draws its
    own rows, as the Sessions list does.
23. `mdshared_term::Screen::resize` does not reflow: a line longer than the new width is cut, and
    the cells stay gone when the screen widens again. A new split pane therefore starts near the
    size it will get, and Chat's drawer shows a split shell at its own size, as a window that
    scrolls sideways, rather than resizing it ("Panes in Chat" in DESIGN.md).

24. The updater writes `claude-switch.exe.new` without a lock: two Windows users updating at once
    (an elevated other admin) can race. Take an exclusive lock around stage and swap, and create
    `.new` with `create_new` and no write sharing (owner, 2026-12-04: for the toolkit).
25. `selfupdate::swap_one`: a crash between its two renames leaves no exe. Recover at the next start
    (rename `.old` back when the exe is missing) or have the installer repair it (owner, 2026-12-04).

### Done in the toolkit

- 15: `termview::BackgroundOpacity` composites the default terminal background and padding
  independently of the chrome veil, with contrast protection and opaque selection/explicit backgrounds.
- 16: `View::cursor_preference` and `Screen::cursor_style_is_explicit` support a host default
  without overriding DECSCUSR, cursor visibility, or wide-character coverage.

## The bridge (`claude-workers`)

- To do with Switch's `command_body` (owner, 2026-12-04): fix `codexCommand`'s reading of
  `pwsh -Command 'a' ; 'b'`, doubled `''` and `bash -x script.sh`, and change Switch's copy in the
  same step so the Workers tab shows what the bridge runs.

The worker-account setting (`claudeAccounts`, `claudeWorkersUse` in `workers.json`) is committed
(3.2.0, `5cc9ca9`) and installed (the installed clone runs 3.6.0). The app's Settings dialog writes
the two keys.

## Recent sessions

- Implemented: Recent/Folders, prompt search and quick switcher, local names, pins, hiding/Undo,
  running/waiting/unseen filters and opt-in name suggestions with review and cancellation.
- Name suggestion tests use an injected fake program. Live Claude authentication, CLI flag
  compatibility and returned titles still need an explicitly authorized smoke test.
- Waiting is deliberately heuristic; see `DESIGN.md` for its limits.

## Reported after 0.1.0 (owner, 2026-11-26)

Status of items 23 to 60 (2026-11-27, merged into `main` after two reviews by Claude Fable and the fixes
of both): built and passing format, lint and the test suite: 23 to 31, 34 to 48, 50 to 55, 57, 58 and 60.
47's `!` toggle followed on 2026-11-28 (`feature/redesign-fixes`). 22, 53 (with Stop agent), 49 (rewind), 56 and 59 were built on
2026-11-27, 49 and 53 against recorded screens and 49 before a live check of 42 and 48 (see the items). Not built:
32 (later; fonts need toolkit work). Item 14 for Settings text rows waits for the toolkit pin move
(toolkit 7da7b22). Nothing was tried against a live Claude Code: the screen shapes the cards read (the
comment field after Tab, permission prompt phrases, full paths in Edit prompts, the /model picker, menu
footers, the Ctrl+B hint), the in-place handover's paste echo within 2 s, two real windows and the pipe
are guesses or unit-tested only; where a guess is wrong the card leaves the prompt to the terminal.
Known and left (owner to decide): a handover made mid-turn misses the rest of that turn; a draft typed
between `/clear` and the handover send makes the handover wait and then stop with the saved file.


Status after the fix rounds on branch `integrate` (2026-11-26; GPT-6.2 Sol workers, two reviews by
Claude Fable): items 1 to 13 and 15 to 21 are built and pass format, lint and the test suite; item 14
is built for the Chat composer only, the text fields belong to the toolkit (asked for in its session).
Nothing below was tried against a live Claude Code session, the real desktop app or a real install:
the owner's checks are what is left. To check live first: the empty-prompt and slash-echo detection
(items 7, 10, 11), the picture send (11), the desktop launch through the package alias (2), Stop via
the CLI's shell manager (17), the new chat's name via `--name` (21), and the installer's PATH task (19).
Item 10 C and D (CLI menus as cards, Quick commands settings) were built later as items 48 and 22.


12. **Chat view text and reading** (owner, 2026-11-26), drawn in artboard E of the mock-ups above:
    - The composer breaks lines inside words ("fo|rce"): wrap at word boundaries, and hyphenate only a
      word longer than the line.
    - Markdown files named in Claude's answers (links and paths such as `docs/TODO.md`) open with one
      click in a side panel through the toolkit's Markdown viewer, with "Open in editor"; files Claude
      wrote or edited in the turn also get a file chip under the answer.
    - Claude's prose and its tool calls look too alike: prose in the body font at reading size with the
      Claude mark, tool calls as compact one-line mono rows on a darker ground (status, tool name,
      target, duration), expandable, indented under the answer they belong to.
    - The composer per item 11: picture thumbnail inside the box, the waiting notice kept as a bar with
      "Send now" and "Cancel", and Send becoming "Queue" during a turn (Done on branch chat-ui-1201: the
      Send button reads "Queue" while a turn runs; the rest of this bullet is not built).
    - Today every item is the same grey card with a small name label (screenshot, owner, same day):
      the user's own messages go right-aligned in a tinted bubble, Claude's answers without a card,
      tool calls as the rows above. The path highlighting also marks words that are not files (seen:
      "enter/leave" inside a Bash command); only paths that exist under the session's folder should
      become links.
    Approved (owner, same day): artboard E as drawn is the target for items 11 and 12.
14. **Text in input boxes cannot be selected with the mouse, and there is no context menu** (owner,
    2026-11-26; seen in the Sessions search box). Expected everywhere text is typed (search, name
    dialogs, new session, settings fields, the Chat composer): click to place the caret, drag and
    Shift+click to select, double-click a word, triple-click all, and a right-click menu with Cut,
    Copy, Paste, Select all. The fields are the toolkit's `mdshared_ui::textfield::TextField` (and the
    composer's own editor), so the fix belongs in the toolkit where possible and then benefits every
    app; tell the toolkit session before building it here.
32. **Font choices** (owner, 2026-11-26) in Settings › Appearance: the interface font, the
    conversation font, and the terminal and code font, each with a size, picked from the fonts
    installed on the system (monospaced ones only for the terminal and code), with a live preview
    and a "Default" entry. Check first what the toolkit's text stack can load (system fonts by
    family name, fallback for emoji and missing glyphs, the terminal's cell metrics after a change);
    whatever the toolkit lacks goes to the toolkit session.
    Toolkit status (2026-11-26): the terminal font (`termview::CellFont::with_family`, metrics
    re-measured from the font) and the conversation's family list (`gfx` rich layout, `richtext`)
    and emoji/glyph fallback exist at 137121c. New toolkit work, waiting on the owner's yes: a list
    of installed families with a monospace flag (`fonts::families()`), and a setter for the
    interface font (today private consts `UI_FAMILY`/`MONO_FAMILY` in gfx.rs; touches every app).

62. **Dark text in a transparent terminal gets a dark outline** (owner, 2026-11-27, two screenshots: the grey
    tool-result rows such as "Shell cwd was reset to ..." and the dim session-name rule "═══ Claude-switch handover
    file · continued ═══"). Selection is fine. With terminal opacity below 100 % dim and dark glyphs show a dark
    fringe around each letter, as if their edges were blended against black (or against an opaque cell background)
    and then laid over the backdrop. Glyph edges must blend with the real background colour (premultiplied alpha,
    grayscale rather than ClearType antialiasing over transparency), and a cell with the default background must not
    paint an opaque box behind its text.
    **App-side fix done; toolkit change outstanding.** Translucent frames now request grayscale font
    masks, including on cells promoted to opaque. Bitmap tests composite grey glyphs over black
    and white. Not checked against the owner's desktop. At e951766, `mdshared-text` already uses
    premultiplied source-over. `mdshared-ui::termview::draw::Background::alpha` calls `for_ink`
    for each distinct foreground, sometimes returning 255 beside translucent spaces. Expose a
    uniform-default-background option on `BackgroundOpacity`: use `normal` on every default cell,
    retaining 255 for selection, block cursor, inverse and explicit backgrounds. Use that option
    here when available. No toolkit or pin change.
    **Later (owner, 2026-11-27: "put 62 on for later"):** the toolkit option above is parked; ask the
    toolkit session for it when this comes back, then move the pin and use it here.
70. **Any popup turns the terminal's transparency off** (owner, 2026-11-27; screenshot: the ⋯ menu
    over a transparent terminal). **Done.** The grid and margins keep their set opacity under
    menus, dialogs, tooltips, toasts, pictures and the undo bar. The overlay has its own solid
    card; only modal dialogs dim the rest of the window with a translucent scrim. A bitmap test
    opens the ⋯ menu over normal and dim glyphs, checks the entrance and settled card, and checks
    tooltip bounds and modal dimming over black and white. The separate per-cell contrast issue
    in item 62 still needs its toolkit change. Not checked on the owner's live desktop.

## Left from the start-up update review

- If an older release becomes latest, or any publisher fails or is cancelled, run **Claude Code withdrawals**
  by hand on `main` to republish the latest release's list.

## Left from the handover progress card review

- With two tabs on one session, the in-place target can differ from the tab that prepared the handover
  (`auto_handover.rs:2213`, `handover_in_place.rs:405`): the target starts a fresh card without the earlier checks
  or the percent, and a hidden card stays in the source tab. Pass the source tab along and move its card.
  (Not done 2026-12-04: the manual path picks its target with `in_place_target` in `compact_open.rs`
  `run_loaded`, and which card is the source's there needs a closer look than this round had.)
- Tests missing: the card from `drop_unwritten_launch` (needs a `Source::Real` fixture with marks awaiting
  a pin), two tabs handing over at once.

## Left from the app self-update review

- The restart is safe only if the new process wins the handover channel (`main.rs:246`,
  `resume_tabs_autosave.rs:456`): an old second window can claim it, or the old process can take over 15 s
  to exit, and then nothing is restored; with reopen set to Never the inheriting window writes `[]` over the
  restart's rows. Write an "update restart pending" marker beside the tabs file and leave the rows alone
  while it exists. Left (`fu-updates`): it changes the handover and autosave paths of every window and
  needs a two-window check in the running app.
- "Restart to update" waits for every open Claude tab, idle ones too (`switch_update.rs:233`); check that
  ended tabs reopen and say "End the Claude Code sessions in your tabs (they reopen after the update)".
  Left (`fu-updates`): it needs the reopen seen in the running app before the text promises it.
- Offline starts wait about 10 s (the app check and the Claude Code lookup run one after the other):
  fetch both lists at once. Left (`fu-updates`): the lookup is started after the app check on purpose
  (review B3 and the start order in DESIGN.md); running them together changes that order.
- The failed-swap test case fails before any rename (a `.old` directory in the way); a failure between
  the two renames is inside the toolkit's `swap_one` and cannot be staged from the app.

## Left from the updaters review (2026-12-03, section B)

Fixed on `fable-fix-updaters` (DESIGN.md, "Claude Code updates at the start" and "At the start"): B1
(the compatibility check publishes only a check of the newest release's tag), B2 and B8 (every action
pinned by commit), B3 (the release becomes the newest after its carry), B4 (a failed install is
remembered for a day), B5 (a window that takes over can check), B6 (handover requests wait for Claude
Code's update), B7 in part (a request of another protocol version is refused with a clear message),
B8 (the mirror reads the update manifest as Switch does, redirects over https only), B9 (the restart
keeps `--theme`). Not run: any workflow (the compatibility check, a release, the mirror on Forgejo).
Left:
- B1, B4 and B5 stay as they are (owner, 2026-12-04, on the recommendation that each only costs a
  delay that Check for updates already gets around): B1, a change to how the workflow calls a
  release's recorder takes effect from the next release; B5, a window that takes over the channel
  waits for Check for updates or the next start; B4, below.
- B7: a newer `claude-switch.exe` still runs the old window's rollover hooks and, on the same request
  version, its handovers; that is by design (the contracts are versioned, DESIGN.md "A window older than
  its file"). Not seen in the running app: the refusal notice of another version.
- B4 (kept, see above): the failure is remembered per version, not per cause: an unwritable folder fixed by hand still
  waits a day unless Check for updates is used.
- Second review (2026-12-03, fixed on the same branch): a pass published while a release's carry ran
  is carried again after the release becomes the newest, and a publish that sees another newest
  release after its upload fails without a marker; the newest release never moves backwards; the
  mirror and Switch read the update manifest from one set of cases; handover requests wait only for
  the installer and say so when they time out; the version notice says older or newer. Left: a held
  request keeps the channel's one instance busy while the installer runs.
- Review round 2 (2026-12-03, `fix2-rest`): the test fixtures are `-text` (a CRLF checkout on the
  Windows runners failed the manifest-vector test, CI on e50eab69); a mismatch is marked only while
  the checked release is the newest; an unchanged `claude-code-ok.txt` is not uploaded again; a
  re-run of the release job sends `make_latest` only for a new release; a request version that is
  not a number says neither newer nor older. Left (U5, accepted): a download whose size or SHA-256
  does not match is also held for a day as a failed install (Check for updates tries it at once).
  Not run: any workflow.

## Left from the rollover-with-running-work review

- Tests: the JSON test checks the stream crate's `background_hold()`, not that `drain`'s `attach(.., true)`
  carries the open job into the TabAuto cursor (tried 2026-12-04: the test's open shell exists only as a
  stream `task_started` event, not in the left transcript, so the tab's own watch has nothing to carry;
  the fixture needs the launch written to the transcript first); the in-place cases of
  `automatic_handover_uses_the_note_and_waits_only_for_a_different_process` use `Source::Demo`, so the
  routing, the carry and the hooks' Line/Ask suppression are not exercised (needs a `Source::Real`
  fixture with hook state).
