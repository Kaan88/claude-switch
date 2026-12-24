# Screen recorder

Records what Claude Code draws on its terminal, for the fixtures Chat's screen readers are tested
against (`bins/claude-switch/src/view/chat/question/fixtures`). Chat reads the CLI's screen before
every key, and none of what it reads is a protocol: when a new Claude Code version draws a prompt,
a menu or its input differently, the fixtures have to be recorded again. This tool starts the real
`claude` in a ConPTY the way Claude Switch starts a Claude tab, follows a script of keys and waits,
and writes snapshots of the screen.

Claude Code updates often. `recorder compat` records every script in `scripts/` from the installed
Claude Code and has Chat's own readers check each snapshot against `expect/`: see "After a Claude
Code update" below. It runs by hand on this desktop and daily in GitHub Actions.

It is a crate of its own, outside the workspace (it has its own `[workspace]` table), so the
release build, `cargo test --workspace` and the notices script never see it. It uses the same
toolkit revision as the app: raise both together.

## Build and run

From this folder, in Git Bash:

    export CARGO_TARGET_DIR=E:/cs-target/recorder CARGO_BUILD_JOBS=2
    cargo build
    REC=$CARGO_TARGET_DIR/debug/recorder.exe
    $REC scripts/idle.txt WORKDIR 100 40 out/idle --model haiku

`WORKDIR` is a scratch folder (never a real project: the model may write files there). Pass
`--model haiku` and keep prompts tiny; each run is a real, paid session of the account the shell is
signed in to (`CLAUDE_CONFIG_DIR` is passed on; every other `CLAUDE_*` and `ANTHROPIC_*` variable is
removed, as the app does). Other arguments go to `claude` as given, for example
`--permission-mode default`, `--permission-mode plan`, `--settings FILE`.

Environment:

- `REC_PLAIN=1`: no `TERM` and none of a shell's other terminal variables, as in a tab of a program
  started from the Start menu before 0.1.3. Claude Code then draws without Unicode (`>`, `[ ]`,
  `√`). Without it the recorder sets `TERM=xterm-256color`, as the app now does, and clears
  inherited `NO_COLOR` so it can capture dim placeholders as well as colours.
- `REC_ENV="NAME=value;NAME=value"`: more variables for `claude`.
- `REC_PROGRAM=<program>`: record this program instead of `claude` (the recorder's own `compat`
  screen was looked at this way).
- `REC_PROJECT=<folder>`: the session's transcript folder, for `tscopy`. It is the account's
  `projects` folder plus the work folder's absolute path with every `:`, `\` and `/` replaced by `-`.

## Scripts

One op per line; `#` starts a comment. Every line is read before the first one runs: a line that
does not read (an unknown op, a number that is not one) ends the script before a key goes.

| Op | What it does |
| --- | --- |
| `start` | Waits for the input box; answers the "trust this folder" dialog and the question about an API key from the environment when they show. It never answers a sign-in or first-run screen: the script ends there. |
| `sleep MS` | |
| `send TEXT` | Bytes to the terminal. Escapes: `\e` Esc, `\r` Enter, `\n`, `\t` Tab, `\s` space, `\xHH`, `\\`. Arrows `\e[A` `\e[B` `\e[C` `\e[D`, Shift+Tab `\e[Z`, Ctrl+C `\x03`, Ctrl+U `\x15`, a paste `\e[200~…\e[201~` with `\r` between its lines. |
| `wait TEXT MS` | Until some row contains TEXT, at most MS. TEXT matches in any case (here and in `need` and `gone`): Claude Code 2.1.341 writes its footers' hints in lower case ("esc to cancel", "enter to continue", "tab to toggle"). |
| `need TEXT MS` | As `wait`, but when TEXT does not show in time the script ends there, before another key goes, in any run (a `wait` ends it only in `recorder compat`). For keys that would do harm on another screen. |
| `gone TEXT MS` | Until no row contains TEXT. |
| `quiet MS MAX` | Until the terminal sent nothing for MS. |
| `snap NAME` | Writes `NAME.txt` (rows, first line `cursor ROW COL`) and `NAME.ansi` (the fixture form). |
| `idle MS NAME` | Logs every burst of output for MS (is the screen quiet?), then snaps. |
| `watch MS NAME` | Snaps `NAME-001`, `NAME-002`, … once a second while the screen changes. |
| `resize COLS ROWS` | |
| `longpaste UNITS TEXT` | A bracketed paste as Chat sends a message of several lines (CR between them): TEXT, then numbered filler lines up to UNITS characters. |
| `tscopy NAME` | Copies the transcript named by the recorded process's live session record from the work folder's transcript directory to `NAME.jsonl`. Fails if the live record or transcript is missing. |
| `agentcopy NAME` | Copies the newest transcript of the work folder and its agents' transcripts and sidecars (`agent-*.jsonl`, `agent-*.meta.json`) into `NAME/subagents/`, where the app's reader finds them beside `NAME.jsonl`. For `agent-message`: whether a message sent while an agent is shown lands in the agent's transcript. |
| `live NAME` | What the recorded Claude Code's live record (`sessions/<pid>.json` in its config folder) names, into `NAME.live.json` (the pid and the record, `null` when there is none), and a copy of every transcript of the work folder in `NAME.transcripts/`, as they are now. For `fork`: whether `/fork` moves the record and when the new session's transcript is written. |
| `taskfiles NAME` | What Claude Code keeps for the newest session's tasks: every entry of the account's `tasks` and `todos` folders named after the session, copied into `NAME.tasks/tasks/` and `NAME.tasks/todos/` as they are now (an empty folder when there is none). For `rewind-task`. |
| `memfiles NAME` | Only in a `recorder compat` script with `#: memory-root`: the work folder's memory folder, where Claude Code was told to keep it, copied into `NAME.memory/` as it is now (an empty folder when nothing was written there). For `memory-write`. |
| `clipimage FILE` | Writes a small PNG as `FILE` in the work folder and puts it on the clipboard, for `send \ev` (Alt+V, as Chat sends a pasted picture). The first call needs an empty clipboard or plain text; a second uses a different colour and checks the first is still on the clipboard. The original text (or empty clipboard) is restored at the end unless something else was copied meanwhile. Uses Windows PowerShell. |
| `help NAME` | `claude --help`, with the same account, into `NAME.help.txt`. |
| `handover NAME TEXT` | Only in `recorder compat`: ends the recorded Claude Code and starts it again as the app starts a new handover session, with the app's own arguments (`compact_open::first_args`, through the check's test program `cli_handover_args`) for a handover that starts with TEXT and is long enough to be read from its file, written to a `handover` folder beside the work folder (outside it, as the app's is). `NAME.args.json` holds the arguments. |
| `reopen NAME` | Ends the recorded Claude Code and starts it again with `--resume` and the id of the branch `NAME` wrote (as the app's Branch opens it), then waits for its input as `start` does. |
| `branch NAME prompt\|answer TEXT` | Only in `recorder compat`: a branch as the app makes one at a message (the first prompt or the last answer that contains TEXT). The newest transcript is copied up to the end of that message's turn, under a new id, by the app's own code (`view::model::branch_cut` and `core::branch`, through the check's test program `cli_branch_write`, which never sees the API key); then `claude -p --resume <id> --output-format json` asks which of the words alpha, bravo and charlie it has replied with. `NAME.id` holds the id, `NAME.json` the answer. |

Lines that start with `#:` are for `recorder compat` (comments to a plain run): `#: args …` (more
arguments for `claude`; `{scripts}` is this folder's `scripts`), `#: size COLS ROWS` (100 x 40
without it), `#: seconds N` (about how long the script takes, for the time left), `#: env
NAME=value` (a variable for `claude`, one per line; a name in capitals, never `CLAUDE_CONFIG_DIR`,
`CLAUDE_CODE_OAUTH_TOKEN` or an `ANTHROPIC_*` one), `#: memory-root` and `#: write-junction`.

`#: memory-root` starts `claude` with `CLAUDE_CODE_REMOTE_MEMORY_DIR`, the variable Claude Switch
sets for a session of a further account whose `projects` folder is a link to the first account's.
Claude Code then keeps the work folder's memory in `<its value>/projects/<project>/memory`. With
such an account the value is the one Claude Switch gives (its own rule, through the check's test
program `cli_memory_root`). With any other account, and with an API key or a subscription token, it is a `.claude` folder
in the scratch folder, which is the same to Claude Code: a memory folder outside the work folder,
under a `.claude` folder, not in its config folder. The run says which one it used. The work
folder's memory folder there is emptied before the script.

Type a prompt and its Enter as separate sends with a pause between them (`send …`, `sleep 800`,
`send \r`); the CLI takes text and Enter in one write for a paste. The model does not always do
what a prompt asks: look at the snapshot (`cat out/x/NAME.txt`) before trusting it. `log.txt` has
the timeline, with every bell and title.

## JSON mode's check (`recorder names`, `recorder stream-check`)

    $REC names CLAUDE_EXE [SDK_D_TS]
    $REC stream-check OUTDIR [report.md]

Use the output of the current `recorder stream`. Each recording's `*.transcripts.json` lists the
transcripts it was expected to copy. A missing manifest, unfinished copy, unreadable transcript or
incomplete record fails the check.

`names` looks for every name Chat depends on in JSON mode (`crates/stream/used.txt`) in the given
`claude.exe`, and for the public ones also in `sdk.d.ts` of the `@anthropic-ai/claude-agent-sdk`
package whose `claudeCodeVersion` is that version. Free, no model call; exit 1 when one is missing.
`stream-check` reads every `recorder stream` recording in a folder with the app's own parser and
state machine (`claude_switch_stream::compat`) and checks each script's expectations
(`compat::expected`), and the transcripts copied beside them (`<name>.transcript.jsonl`) for record types
Switch has not classified; exit 1 when one fails. `.github/workflows/cli-compat.yml` runs both for a
new Claude Code version, after the screen check, and the version's issue lists what failed.

## Stream recordings (`recorder stream`)

Claude Code's JSON mode (docs/JSON-MODE.md): `claude -p --input-format stream-json
--output-format stream-json --verbose --permission-prompt-tool stdio`, held over pipes, no ConPTY.
The environment is the app's own (`core::launch::child_removals`: every `CLAUDE_*`, `ANTHROPIC_*`
and `CLAUDECODE` variable removed; `CLAUDE_CONFIG_DIR` passed on for a further account), so it can
be run from inside another Claude Code session. A new session gets its id from the recorder
(`--session-id`), as the app gives one.

    $REC stream stream/plain.txt WORKDIR OUTDIR

It writes `<name>.jsonl` (every line from the CLI), `<name>.stdin.jsonl` (every line to it),
`<name>.exchange.jsonl` (both, timed, with the notes), `<name>.log` and `<name>.stderr.txt`.
`REC_ENV` works as for screens; `REC_NO_PROMPT_TOOL=1` leaves out `--permission-prompt-tool stdio`.
File checkpointing is on (`CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`), as in the app's JSON
tabs, so `rewind_files` can restore what a script wrote.
Each run is a real, paid session: pass `--model haiku` (the scripts do) and use a scratch folder.
Files a script needs in its work folder are in `stream/files/<script>/`; copy them in first.

| Op | What it does |
| --- | --- |
| `say LABEL TEXT` | A user message with a fresh uuid, kept as `$LABEL` (`-`: no label). `\n` is a new line. |
| `sayx LABEL JSON TEXT` | The same with more fields on the message (`{"priority":"now"}`). |
| `picture LABEL FILE TEXT` | A message with an image block (a PNG or JPEG in the work folder) and text. |
| `request SUBTYPE {fields}` | A control request; its id is kept as `$req`. `$LABEL` is replaced in the fields. One the app sends is written by the app's encoder; with fields the app never writes for it, the run ends. |
| `requestx SUBTYPE {fields}` | The same, written as the script has it on purpose (an exploration of a form the app does not send), and noted. |
| `raw JSON` | A line as given, with `$LABEL` replaced. |
| `expect PATTERN MS` | Until a line from the CLI matches: `type`, `type/subtype`, `*`, each optionally `~text` (`control_request/can_use_tool`, `assistant~"tool_use"`). It moves past every line it reads, matched or not. `need`: the same, and the script ends when it does not come. |
| `answer HOW [TEXT]` | Answers the oldest unanswered `can_use_tool`: `allow` (the input back unchanged), `allow-merge JSON` (fields added to the input: a question's `answers`), `allow-input JSON`, `allow-grant N` (with suggestion N granted), `deny TEXT`, `deny! TEXT` (with `interrupt`), `raw JSON`, `error TEXT`. |
| `quiet MS MAX`, `sleep MS` | |
| `close MS` | Closes stdin and waits for the exit; notes how long it took and the code. |
| `kill` | |
| `resume [ARGS]` | Ends the process and starts it again with `--resume` and the current session. |
| `tscopy NAME` | The current session's transcript (and its `subagents`) as it is now, and the work folder's transcripts by size. |
| `live NAME` | The live record `sessions/<pid>.json`. |
| `procs NAME` | The process tree under Claude Code: names, memory, windows. |
| `find NAME TEXT` | Every process on the computer whose command line holds TEXT (what an end left running). |
| `grab LABEL PATTERN /pointer` | A value from the latest matching line, kept as `$LABEL` (a task id for `stop_task`). |
| `write NAME TEXT`, `note TEXT` | |

`#: args ...` lines add arguments; `{work}` is the work folder, `{scripts}` the scripts' folder.

A recording becomes a fixture of `crates/stream` with `stream/redact.py` (it takes out the
account's e-mail, the home folder, the person's own skills and the MCP servers' names):

    python -I stream/redact.py OUTDIR ../../crates/stream/fixtures/<version> plain sends ...

The crate's tests read every fixture with the app's parser and replay them through its state
machine. `resume-back.txt` and `host-dies.txt` were run by hand (a session id written in;
the recorder ended from outside), and `messages-in.txt` needs a message sent to it from another
session while it waits.

## From a recording to a fixture

1. Replace personal text in the `.ansi` file: the user name, the work folder's path, the account's
   plan and folder names, anything from MCP servers or skills.
2. Copy it to the fixtures folder with LF line endings and add its constant in
   `view/chat/question/screens/recorded.rs`. The loader there (`recorded`) reads the header lines
   (`@size`, `@wrapped`, `@modes`).
3. To see what the gates make of a whole folder of recordings without making fixtures:
   `CS_PROBE_DIR=<folder of .ansi files> cargo test -p claude-switch probe_recordings -- --ignored --nocapture`.
4. Delete the scratch sessions the runs left in the account's `projects` folder.

`docs/DESIGN.md` ("Chat over the terminal") lists which states were recorded and when.

## After a Claude Code update

`recorder compat` finds out whether Chat still reads the installed Claude Code. For each script in
`scripts/` it starts `claude` in an empty scratch folder, plays the script and takes its snapshots;
then the app's own readers say what each snapshot is (the ignored test `cli_compat` in
`bins/claude-switch/src/view/chat/question/screens/compat.rs`), and that is compared with
`expect/<script>.expect`. Nothing is compared as text or pixels: a screen that moved or was
reworded passes as long as Chat reads the same thing from it.

The scripts cover every state Chat reads: the idle input at the start, after a turn and after
`/clear`; typed, pasted and wrapped input; a running tool and text typed meanwhile; Esc during a
turn and right after a send; a question, a typed answer, a form and its review; permission
prompts (Bash, Write, a subagent's, two calls of one message), a prompt answered No, a call a
deny rule refuses, a call auto mode blocks and the list of blocked calls with a call marked and
unmarked; plan approval; the rewind list; the panels of `/model`, `/config` and `/permissions`;
Claude Code's own Ultracode switched on and off through the `/effort` panel and with
`/effort ultracode` (`effort-ultracode`: where the screen says it afterwards, as the effort chip
reads it; it never sends a level and never presses Enter in the panel, both of which save the
level in the account's `settings.json`);
an effort level set for this session only in the `/effort` panel, one Right and `s`, as Chat
drives it (`effort-session`);
where the terminal card's rows start (a running call in `working`, its bullet lit or not, and an
answer's `●`/`⏺` bullet at column 0 in `context`).

`preview` and `preview-form` (added and first recorded 2026-11-28) ask a question whose options have
previews, and a form of three questions (one with previews, a multi-select with a typed answer, a
single choice) through its review to Submit. They snap every step and copy the transcript while
the question waits and after: the check's `asked` key says whether Claude Code holds the call in
the transcript while it asks (Chat's preview pane and form tabs are built from that call), and
`side` whether the preview box beside the choices was found. Claude Code holds the call in the
transcript while it asks in some runs and not in others, so `asked` accepts either (` || `).

`config-list` is not about Chat: it searches `/config` for the label of every entry Settings ›
Claude Code › Advanced writes (`crates/core/src/cc_config.rs`; after changing that table, write the
script and its `expect` file again with `python -I tools/screen-recorder/config-list.py`) and checks
that each still shows. Entries `/config` lists only in some contexts (the table's `WHEN`: fullscreen
mode, an IDE, agent teams, a feature flag) may be missing: their expectation (`shows-any`) accepts
`/config`'s "No settings match". It makes no model request
and changes nothing, but Claude Code still writes its bookkeeping into the config folder, so run
it with a scratch one that is signed in for this alone (`claude auth login` with
`CLAUDE_CONFIG_DIR` set to an empty folder):
`pwsh tools\cli-compat.ps1 -Only config-list -ConfigDir <scratch folder>`. An entry the account's
plan or flags hide and that is not in `WHEN` shows as not shown; `docs/DESIGN.md` ("Claude Code's
/config") says which can.

Some of what Chat relies on is in Claude Code's files, not on its screen, and these scripts
check those too:

- `queued`: a message sent while a turn runs, as Chat's Send does it then (two distinct pictures from the
  clipboard with Alt+V, waiting for each marker, then the caption and Enter). `first_picture` should
  show `[Image #1]`, `second_picture` should show both `[Image #1]` and `[Image #2]` in that order,
  and `typed` should show the caption after both. The input holds it, then reads
  empty again while the turn goes on; the transcript records it as a `queued_command`
  (`commandMode: "prompt"`, `origin.kind: "human"`) with both pictures under `attachment.prompt`,
  read as a prompt during the turn that starts none and whose pictures load; the records carry
  `thinkingDisplay: "updates"`; and the rewind list after the turn shows the message (Chat offers
  Rewind to it). Thinking shown as updates cannot be asked for from a script (Claude Code chooses
  it; `--thinking-display` takes only `summarized`, `omitted` and `highlights`), and Haiku leaves
  that thinking's text empty: the check sees the mode, not text shown as an answer.
- `queued-text`: three messages sent during a turn as Chat sends them, a one-line text, two lines
  and a long line, each entered once the input shows it (the long one as `[Pasted text #1]`).
  Between them the input reads empty again while the turn goes on, and the transcript records all
  as messages during the turn, which starts no other (the long one inside `<pasted_content>` tags,
  which the reader takes out).
- `queued-esc`: two messages waiting in Claude Code's queue, then Esc (Chat's Stop). Claude Code
  does not put them back on its input: it sends them as the next turn (ordinary prompts), and the
  input reads empty, so Chat's take-back has nothing to do. Its
  `[Request interrupted by user for tool use]` user text is read as a notice, not a prompt.
- `handover`: a new handover session started with the app's own arguments reads its long
  handover from its file outside the project folder without a permission prompt, in manual mode
  (the app allows exactly that file); and a command typed during a turn and not entered stays on
  the input after the answer, and one Ctrl+U takes it off (what Chat relies on to take a command
  of its own off again).
- `long-paste`: a handover continued in place is pasted as one message of many lines, up to
  15,000 characters (a longer one is read from its file). Claude Code shows it as its paste
  marker within the 5 seconds Chat waits for it before Enter, and answers it once entered.
- `joined`: accents and joined emoji pasted into the input. Claude Code composes accents, draws only
  the first part of an emoji with a skin tone or a family, and puts a blank of its own behind a
  symbol that can take a skin tone; Chat must take what it draws for the message before Enter. No
  model request.
- `context`: `/context` after one turn. Chat must find its `<local-command-stdout>` result.
  Chat keeps the transcript's grid colours (SGR) when present and renders plain output when
  Claude Code writes none.
- `queued-now`: two messages waiting in Claude Code's queue, then Ctrl+X Ctrl+S (Chat's Send now
  on a queued message). The screen names that key under the queue ("Queued · ctrl+x ctrl+s to
  send now"); the key hands both to the running turn at once (moving the running command to the
  background) and stops nothing: the transcript records both as messages during the turn, in
  order, and the turn stays the first prompt's.
- `shell-paste`: `!echo shellcheck` pasted into the empty input, as the composer's `!` toggle sends
  a command, then Enter. Not recorded yet: whether the input then shows shell mode as
  `! echo shellcheck` on the cursor's row, which Chat waits for before Enter.
- `symlink-write`: a Write into a folder reached through a junction outside the work folder, as a
  further account's auto-memory goes through its `projects` link. Not recorded yet: that the
  prompt reads "This will modify <real path> (outside working directory) via a symlink" above
  the file's rows, which Chat marks as a warning; that in a terminal shorter than the prompt its
  top is off the screen; and that after the terminal grows Claude Code draws it again whole (Chat
  gives a closed drawer's terminal rows for that). With `#: write-junction` the recorder sets up
  and verifies the scratch junction before starting Claude Code, skipping with a reason if it
  cannot. The script starts in `default` (manual) permission mode and still requires the prompt.
- `memory-write`: a memory file written while Claude Code is told where its memory is
  (`#: memory-root`). The variable is internal to Claude Code and may change with any version, so
  this is what guards it: the turn must end at the input, not at a permission prompt, and the file
  must be in the memory folder under the folder named. Not recorded yet.
- `branch`: two turns, then two branches written by the app's own code: one cut at the end of the
  first turn, one at the end of the newest. Each resumes in print mode under its new id and
  remembers the turns before its cut only; the first is also opened in the terminal (`reopen`),
  which shows the first turn and not the second, with its input ready. And `claude --help` still
  lists `--resume` and `--fork-session` (Open a copy and Branch use them).

### On this desktop

    pwsh tools\cli-compat.ps1 -ConfigDir $env:USERPROFILE\.claude-accounts\<name>\cli

It checks the newest Claude Code release, not only the installed one: when the installed `claude` is
older, the script downloads the newest `claude.exe` from Claude Code's own download address (as
`https://claude.ai/install.ps1` does, SHA-256 checked) into
`%LOCALAPPDATA%\claude-switch-cli-compat\claude\<version>` (the newest three are kept) and puts it first
on `PATH` for that run only, with `DISABLE_AUTOUPDATER=1`. Nothing is installed, so a version can be
checked before updating and Claude Code's auto-update can stay off. `-Version installed` checks the
`claude` on `PATH`, `-Version stable` the stable channel, `-Version 2.1.332` that version.

It builds the recorder and starts `recorder compat` with that account (`CLAUDE_CONFIG_DIR`; without
`-ConfigDir`, the signed-in account whose `projects` folder was written least recently). Before
that, and without an account, it checks that the installed `claude.exe` still contains every key
(`key:`) and label (`"Label"`) of `crates/core/src/cc_config.rs`, the `/config` entries Settings ›
Claude Code › Advanced writes: `MISSING   /config key …` names one Claude Code renamed or dropped,
and makes the run's exit code 1. `-KeysOnly` runs only that (a few seconds; GitHub Actions runs it
too, as a warning). Other switches: `-Only idle,plan` (some scripts), `-OnlyIfNewVersion` (do nothing when this Claude Code
version was already checked in full; the last one is kept in
`%LOCALAPPDATA%\claude-switch-cli-compat\last-checked.txt`), `-Model`, `-Out`, `-Plain`. Run it from
a terminal of at least 100 columns; with `CARGO_TARGET_DIR` set, both builds go there.

The run shows on a screen of its own:

- at the top the Claude Code version and the one checked last, the account (its folder's name), the
  model, the time, the estimated cost so far, and a bar with the scripts done and the time left;
- one row per script: queued, recording or checking (a spinner), `pass 6/6`, `FAIL 2/3` or
  `ERROR`, how long it took, and the first thing that does not match;
- under them the terminal being recorded, as Claude Code draws it;
- at the end a summary: scripts passed, failed and skipped, time, cost, where the report is, and
  for every state that does not match what Chat expected and what it read, with the recording.

Keys: Up and Down choose a script, Enter shows its states and the screen of the first one that
does not match (Up, Down, PgUp, PgDn scroll; Enter or Esc go back), `r` records the chosen script
again, `q` or Ctrl+C stops. The screen also ends when the worker stopped unexpectedly (a panic),
and gives the terminal back. However it ends, the scratch folder (`%TEMP%\cs-compat`) is removed,
and from the account's folder the scratch transcripts (`projects\…-cs-compat-work`, only that
folder) and the files named after those sessions (`plans`, `session-env`, `file-history`). `queued` puts two
small pictures on the clipboard in turn and puts its text back at the end; it refuses to start when the
clipboard holds anything but plain text. What
stays in the account is Claude Code's own bookkeeping: the scratch folder's entry in `.claude.json`,
its lines in the prompt history, and a small file in `shell-snapshots` per session that used Bash
(they carry no session name, so they cannot be told from those of other sessions).

The recordings and `report.md` (the summary again, with a table of the scripts) and `summary.json`
go to a new folder under `%LOCALAPPDATA%\claude-switch-cli-compat\runs` (the newest five are kept);
the path is printed at the end. Exit code 0: every state reads as expected; 1: some do not, or a
transcript holds a record type Switch does not know; 2: the check could not run. Output that is not a terminal, or `-Plain`, gives plain lines instead of the
screen: `ok        idle/start`, `MISMATCH  two/second  kind: expected "permission", got "…"`.

**Record types.** At the end of a run every session transcript it wrote is read for record types that
`crates/core/src/records.rs` does not name. Switch takes such a record for a change of the
conversation, so handover summaries go stale and sessions are not cleaned up; the check fails (exit
1, `UNKNOWN   transcript record type "…"`, its own part of the report) so that this is seen with the
version that brings it. Find out what writes the record, then give it a kind there: bookkeeping only
when it can never hold or announce part of the conversation. The scripts do not use every feature,
so also look over an account's real sessions now and then (it prints type names and counts, nothing
else):

    $REC records %USERPROFILE%\.claude\projects\<project> ...

### In GitHub Actions

`.github/workflows/cli-compat.yml` runs daily and from the Actions tab ("Run workflow"). A first
job asks `downloads.claude.ai` (what the native installer installs; the npm registry as a second
source) for the newest version and looks for that version's marker in the Actions cache; only for
a new version, or when started by hand, a Windows job installs Claude Code with the installer,
builds the recorder, runs `recorder compat --ci --oauth-token-env CLAUDE_CODE_OAUTH_TOKEN
--api-key-env ANTHROPIC_API_KEY`, uploads the
recordings as the artifact `cli-compat-<version>` and writes the report into the run's summary.
The version is the one installed (`claude --version`): when the installer installs another one
than the newest found, the run says so in a warning and the artifact, the issue and the marker
name the installed one. As the marker names the installed version, the Windows job also looks
for that one's marker right after installing, and records nothing when it is there (unless
the run was started by hand): while the installer lags behind the newest release, the
installed version is not recorded again each day. When states do not match, it opens the issue
"Chat: screens changed in Claude Code <version>" with the report, or updates it when it is
already open; when it was
closed (the version was checked again after the cache let go of its marker), the report goes
there as a comment and the issue stays closed. The run stays green with a warning. When the
JSON-mode recordings run past their step's limit (after the screens and the names finished), the
issue says "did not finish" with the script that was being recorded, once per version: a closed
issue that already says it gets no comment again, and no marker is written, so the version is
checked again on each run (and the job is red). A run
that could not check anything (the key is refused, the check does not build, Claude Code does not
start) is red and is tried again the next day.

A version that passed whole (the marker's `ok`: screens, names and JSON recordings) is published
for Switch's start-up update: the job `publish` adds it to `claude-code-ok.txt`, an asset of the
newest release, joined with the lists of the releases before it (a release made meanwhile has
none yet; `tools/write-claude-code-ok.ps1` keeps the newest 20, oldest first), which Switch
reads at `https://github.com/<owner>/claude-switch/releases/latest/download/claude-code-ok.txt`
without credentials; the release workflow carries the file on to each new release. A mismatch,
an error, a version already checked (not recorded again) and a partial run (`only`) publish
nothing. The step's script is run in the recorder's tests with a stand-in `gh`
(`publishing_adds_the_passed_version_to_the_newest_releases_list`).

It needs the repository secret `CLAUDE_CODE_OAUTH_TOKEN` (a token made with `claude setup-token`)
or, as the fallback, `ANTHROPIC_API_KEY`: on GitHub, Settings > Secrets and variables > Actions >
New repository secret. The token is used whenever it is set. It is tied to the owner's Claude
subscription, and the runs count against that plan's usage; Anthropic's docs allow it for running
the unmodified Claude Code in CI, which is what the workflow does. The API key's account has only
promotional credit, which Claude Code cannot spend, so the key is kept only for when there is no
token. Until one of them is there every run ends green with the notice "Neither the secret
CLAUDE_CODE_OAUTH_TOKEN nor ANTHROPIC_API_KEY is set".

`--oauth-token-env NAME` takes the token from that variable; when the variable is empty or unset
the run falls back to `--api-key-env`'s key (without `--api-key-env` it stops: "NAME is not set").
Either way there is no sign-in: the recorder writes a config folder of its own that marks the
first-run screens as done (`.claude.json`: `hasCompletedOnboarding`), and for a key also the key as
accepted (`customApiKeyResponses.approved` with the key's last 20 characters); `start` answers the
folder trust dialog. The token goes to `claude` as `CLAUDE_CODE_OAUTH_TOKEN`, and no
`ANTHROPIC_*` variable goes with it (Claude Code would use an API key before the token; checked
with `claude auth status` on 2.1.333: `oauth_token` with the token alone, `api_key` with both).
The workflow gives its steps the key only when there is no token. A snapshot never holds a key:
what the CLI shows of one is starred out. Only the two recording steps, and the scrub before the
upload (below), have a secret in their environment: the check is built in a step before them, and
the recorder removes both (`ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `REC_ENV` and the names
given) from what cargo and the
check's test program see, so no build script or proc macro can read them. For JSON mode the
secret reaches `recorder stream` through `REC_ENV`, which `claude` itself never gets. Nothing
prints either: the command lines name the variables, never their values. No helper the recorder
starts (a shell for `mklink`, `claude --version`, PowerShell for the clipboard and the process
list) gets either variable, `REC_ENV` or a name given with `--…-env`; only `claude` gets the
secret, by name. After each script and at the end the recorder replaces every run of 12 or more
characters of the secret in what it wrote (the logs, the recordings, the transcripts it copied,
the report) with `[secret]`, saying only how many files it changed: a secret a snapshot wrapped
over two rows, or a raw log cut with an escape sequence, is caught in each piece of 12 or more
characters, so at most 11 of its characters stay on either side of a cut (and the public prefix
`sk-ant-oat01-` is replaced wherever it stands). A recording step ended by its time limit, a
cancel or a crash never gets that far, so the workflow's step "Take the secrets out of the
recordings" runs `recorder scrub <out>` (the same replacement, with both secrets in that step's
environment only) however the run ended, over the terminal and the JSON recordings, and the upload
and the issue (whose body is the report) go only when it worked. It fails (exit 1) on anything it
could not scrub: a folder it could not list, a file it could not read or write (one held open
without sharing), and any link or junction, which it never follows; it names each, never a
secret. No helper (`taskkill` included) gets a secret either. Known limit: a process of a
recording step that outlives the step (an orphaned `claude` or tool still writing after the step
was ended at its limit) could append to a file after this scrub; the upload follows at once, so
the window is short, but it is not closed (the scrub cannot wait for processes the recorder no
longer knows about). So the uploaded artifact holds no secret even if Claude Code or a tool
printed it.

The daily run checks the newest release's code with the scripts and expectations of `main`: they
are not part of what users run, so a test that a new Claude Code made out of date is put right
without a release of Switch. A file the release does not have yet is not used, nor one that changed
together with the app since (one merge into `main` counts as one change): it waits for the release
that has both. The input `tests`
tries those of another branch; such a run publishes nothing and is red when a screen does not match.

### Fixed without a person

When the first whole run of a version finds screens that do not read as expected, it starts
`.github/workflows/compat-autofix.yml`, once per version (by hand: "Run workflow" with the number
of the failed run):

1. Opus reads the recordings, those of the version before and the released readers, and says whether
   the tests are out of date, Switch needs a fix, or neither is clear. Only in the first case it
   changes the tests.
2. `tools/compat-autofix/guard.sh` takes only changes to existing scripts and expectations of the
   scripts that failed, at most 300 lines, and none to how a script starts Claude Code. A script may
   type only what it typed before and bare keys, since it runs before anyone has read it.
3. The change becomes a pull request. CI (Windows and Linux) and the changed scripts, recorded again
   with the real Claude Code, must pass.
4. A second Opus session, on high effort and without the first one's words, reviews it.
5. Approved, it is merged and the version is checked whole again. That check alone approves the
   version for users, and closes its issue.

In every other case the version stays unapproved and its issue says why; nothing is merged unless only
the last check failed. Each session stops at $15 of API prices. Neither
session can run commands, reach the web or write to GitHub. Both use `CLAUDE_CODE_OAUTH_TOKEN`, so
they count against the plan's usage. The repository must let workflows open pull requests: Settings
> Actions > General > "Allow GitHub Actions to create and approve pull requests".

### What a run costs

The scripts make about 32 model requests (15 of the 17 scripts talk to the model; a failed script
is recorded once more before it counts). The failed try's recordings are kept beside the final ones,
in `<script>.try1` (`.try2` and on with `--retries`; also when `r` records a failed script again),
so the uploaded artifact shows what a flaky try read; only the folder named after the script is
checked, so a kept try changes no result. A kept try is small for most scripts (a few kilobytes of
screens; more for scripts whose states copy transcripts in, `live` and `memfiles`), and there is at
most one extra folder per failed script with the default single retry. A full run with Haiku 5.5 on Claude Code 2.1.332 takes
four to six minutes and comes to about $0.13 at API prices (measured: 31 requests in 4:15, no
script recorded twice; the four scripts about messages sent mid-turn and Branch are about $0.04 of
it): nearly all of it is Claude
Code's own system prompt, sent with each request. On a subscription account it counts against the
plan's usage instead. The estimate on the screen is what the transcripts hold, so requests Claude
Code makes on the side (titles, auto mode's checks) are not in it.

### Reading a failure

Each line names a script, a state (the snapshot's name) and a key:

    MISMATCH  two/second  kind: expected "permission", got "permission-unread"

Open `<run>\two\second.txt` (the screen as text; `.ansi` is the same with styles, the fixture
form) and `<run>\two\log.txt` (the timeline). Three things can be behind it:

- The model did not do what the prompt asked (it asked back, called another tool): the screen
  shows it. Run that script again (`r`, or `-Only two`); a script that fails is already recorded
  twice.
- Claude Code draws the screen differently and a reader no longer takes it: fix the reader in
  `view/chat/question/screens.rs` or `view/chat/submission/screen.rs`, sanitise the recording into
  a fixture ("From a recording to a fixture") and add a test for it in `recorded.rs`. Keep the old
  fixture while both versions are in use.
- Chat reads the screen correctly and only the expectation is out of date (a choice was reworded,
  a panel has another row): change `expect/<script>.expect`.

Fixtures and offline checks (`CS_COMPAT_RECORDINGS=… cargo test … cli_compat`) only prove the
readers against saved screens: raising the checked Claude Code version (`claude-code-ok.txt`)
needs a live `cli-compat` run that passes whole against the real CLI, including any changed script.

`recording: expected "a snapshot", got "no recording"` means the script ended before that
snapshot: a `wait` ran out (`aborted.txt` is the screen at that moment, and the report names the
wait), usually because the screen before it already went wrong. A script stops there on purpose:
the keys after a wait were written for a screen that is not there.

### Scripts and expectations

A script is a file in `scripts/` (see "Scripts" above for the ops and the `#:` lines). Its
expectations are in `expect/<name>.expect`: a `[state]` section per snapshot to check, with
`key = value` lines; `#` starts a comment. Only the keys a section names are compared. In a value
`*` stands for any text (use it for what depends on the account, the path or the model's wording),
runs of blanks count as one and `\n` is a line break.

| Key | What the readers say |
| --- | --- |
| `kind` | `idle` (the empty input), `input` (it holds text), `working`, `question`, `review`, `permission`, `permission-unread` (looks like a prompt but cannot be answered), `blocked` (the list of calls auto mode blocked), `plan`, `menu`, `panel`, `rewind`, `rewind-actions`, `menu-unread`, `full-screen`, `unknown` |
| `input` | The one-row input's text; `-` when it is not read |
| `send`, `working`, `attention`, `esc` | `yes` or `no`: a message may be sent now; a turn runs; the tab asks for a permission; the panel's footer offers Esc |
| `mode` | The permission mode under the input: `Manual`, `Auto`, `Plan`, …; `-` for none |
| `title` | The question asked, a panel's title, the prompt a rewind quotes |
| `choices`, `count`, `highlight` | The rows joined with ` \| `, how many, the highlighted row's text |
| `body`, `request` | A permission prompt's rows above its question; all its rows from its top rule, as the card for a prompt no pending call covers shows them |
| `marks`, `pending`, `esc-does` | In the list of blocked calls: each call's mark (`none`, `approve`, `retry`), the row saying what Esc will do, the footer's words for it (`close`, `approve 1 blocked`); `title` is the tab's note and `body` the highlighted call's rows |
| `warning` | The rows of Claude Code's warning about where a file tool really writes ("This will modify … via a symlink"), from a prompt whose top is on the screen; `-` for none |
| `tell`, `keep` | The declining row of a permission prompt and of the plan approval |
| `notes`, `rows`, `answers` | A question's descriptions, a panel's rows, a review's `question = answer` pairs |
| `answer`, `lines`, `wrapped` | This text reads back exactly on the highlighted row; the input shows this text of several lines; this long line |
| `sent` | The input shows this message as Chat's echo check before Enter takes it (as typed, wrapped, or as the paste marker) |
| `shows`, `hides` | Every text of the value (` \| ` between them) is somewhere on the screen, or none is |
| `activity` | The name of another snapshot of the script with the same rows down to the input box's bottom rule (Chat's activity digest: what redraws under the rule, such as the list of background agents, is no activity) |
| `dialog` | The readers of menus, questions and dialogs that find one on the screen, commas between; `none` when none does |
| `card` | The first row the terminal card shows: `call: TEXT` at a tool call (`Bash(…)`), whether its bullet (`●` or `⏺` at column 0, which blinks while the call runs) is lit or not; `bullet: TEXT` at a message's bullet; `top: TEXT` when the card falls back to the bottom rows; `-` for none |

A section can also name a file the script wrote instead of a snapshot (the check looks for
`<state>.ansi`, then these):

| File | Keys |
| --- | --- |
| `<state>.jsonl` (`tscopy`), read by the app's transcript reader | `prompts` (each prompt joined with ` \| `, ` (during a turn)` after one sent while a turn ran, ` [N pictures]`), `pictures` (`yes` when every picture of such a message loads, `none` for none), `turn` (the prompt that started the newest turn), `answers`, `thinking` (the `thinkingDisplay` values of records with thinking), `phase` (the newest record's phase: `active`, `end-turn`, `unknown`; `end-turn` after a local command typed at rest whose output ended it), `outputs` (each command output row as `NAME: colours` or `NAME: plain`: whether the reader kept colour codes beside its text) |
| `<state>.json` and `.id` (`branch`) | `resumed` (`yes`: answered under the copy's id), `words` (which of alpha, bravo, charlie the answer names) |
| `<state>.memory/` (`memfiles`) | `files` (the files' names, ` \| ` between, `-` for none), `holds` (the value itself when a file there contains it, else `not found`), `lacks` (the value itself when none does, else `found`) |
| `<state>.help.txt` (`help`) | `flags` (the value itself when `claude --help` lists every flag of it) |

To write or renew expectations, look at what the readers make of a run's recordings, printed in
this form:

    CS_COMPAT_RECORDINGS=<run folder> cargo test -p claude-switch compat_facts -- --ignored --nocapture

and to check recordings again without recording (after fixing a reader):

    CS_COMPAT_RECORDINGS=<run folder> cargo test -p claude-switch cli_compat -- --ignored --nocapture

(The run folder as an absolute path; `CS_COMPAT_ONLY=two,plan` for some scripts,
`CS_COMPAT_SUMMARY=<file>` for the result as JSON, `CS_COMPAT_EXPECT=<folder>` for other
expectations than this folder's.) A new state Chat reads gets a script or a snapshot in one, a section in its `.expect` file, and,
when a reader needs it, a key in `compat.rs`. Keep prompts tiny and commands harmless: the model
works in the scratch folder, with the permission mode the script's `#: args` line gives.

### Recordings still to make

Use a fresh PowerShell 7 shell on Windows, in this folder, signed into a test account. These
checks use real requests. The scripts in `manual` stay out of the daily check until there are
verified recordings and expectations. Keep captures local. Remove names, paths, credentials
and unrelated sessions before sharing anything.

```powershell
cargo build --locked
$rec = Join-Path (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory 'debug\recorder.exe'
$config = $env:CLAUDE_CONFIG_DIR ?? (Join-Path $HOME '.claude')
$env:REC_ENV = "CLAUDE_CONFIG_DIR=$config"
$out = Join-Path $env:TEMP ("cs-probes-" + [guid]::NewGuid())
function New-ProbeFolder($name) {
    $work = (New-Item -ItemType Directory -Path (Join-Path $out $name)).FullName
    $env:REC_PROJECT = Join-Path $config ('projects\' + ($work -replace '[^a-zA-Z0-9]', '-'))
    $work
}
claude --version
$out
```

1. **Run anyway.** Check the auto-mode refusal, reason and command in `blocked.jsonl` against
   `asked.ansi` and `narrow.ansi`. Capture the title, command wrapping, full key legend and position
   relative to the input. Distinguish “allow for this session” from “always allow”. If Claude
   stops without a reason or runs the command, the missing prompt proves nothing. The script
   sends no answer.

   ```powershell
   $work = New-ProbeFolder 'retry'
   $probe = (Resolve-Path scripts\block-probe.json).Path
   & $rec manual\run-anyway.txt $work 100 40 "$out\retry-screen" --model haiku --permission-mode auto --settings $probe
   ```

2. **Code Mode.** Check the working screen during the 20-second wait against `code.jsonl`.
   Look for `repl-mode`, a `REPL` call, `isVirtual` calls and their results, and `Poll`. A Chat
   should show the script folded, the reads and edit once each, and no question for a poll.
   Open that session in Switch after recording. Send a small follow-up and confirm that the
   newest `repl-mode` in the live transcript still says `true`. An ordinary turn or an unanswered
   permission request is inconclusive.

   ```powershell
   $work = New-ProbeFolder 'code'
   'alpha' | Set-Content "$work\first.txt"
   'beta' | Set-Content "$work\second.txt"
   $env:REC_ENV = "CLAUDE_CONFIG_DIR=$config;CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1"
   try {
       & $rec manual\code-mode.txt $work 100 40 "$out\code-screen" --model haiku --permission-mode acceptEdits --allowedTools 'Bash(sleep 20)'
   } finally { Remove-Item Env:REC_ENV }
   ```

3. **A live session’s status.** Run the first block in this shell. From a second PowerShell
   shell using the same account, run the second block three times. Record the fields and the
   matching terminal screen while the command runs, while permission to edit waits, and at the
   idle prompt after declining. Verify a consistent session and PID, the JSON shape, and whether
   `status` reads `busy`, `waiting` with `waitingFor`, then `idle`. Keep only this test session.
   If a saved permission skips the question, repeat with a fresh test account.

   ```powershell
   $work = New-ProbeFolder 'status'
   Set-Location $work
   claude --model haiku --permission-mode default --allowedTools 'Bash(sleep 20)'
   # Type: Run sleep 20 in Bash, then use Write to create probe.txt with the word test.
   ```

   ```powershell
   $rows = claude agents --json --all | ConvertFrom-Json
   $rows | Where-Object { $_.cwd -like '*cs-probes-*\status' } |
       Select-Object kind,sessionId,pid,status,waitingFor | ConvertTo-Json -AsArray
   ```
