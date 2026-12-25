# claude-switch: design

A small desktop app that knows the owner's Claude accounts, lists every Claude Code session on
this computer with its working folder, and opens one with a click: in the Claude Code CLI or in the Claude
desktop app, as the chosen account. A session can be carried to the other app or the other account.
It is made for Windows first; Linux and macOS builds exist too, and what differs there is in
`LINUX-PORT.md` and `MACOS-PORT.md`. Besides Claude Code it opens native tabs, Switch's own agent
(`NATIVE-AGENT.md`).

Built with the owner's toolkit (`markdown-shared-rs`: `mdshared-ui` with the `host` window loop,
`mdshared-app`, `mdshared-term`, `mdshared-pty`). The crates:

- `crates/core` (`claude_switch_core`): everything that is not a window. Plain data and functions, tested
  against temporary folders. No toolkit dependency.
- `crates/claude-cli` (`claude-cli-compat`): the readers of Claude Code's terminal screens and
  transcript conventions, shared with the Workers bridge. No process, account or network access.
- `crates/stream`: Claude Code's JSON mode over pipes (`JSON-MODE.md`).
- `crates/opencode` (`opencode-cli`): runs the OpenCode CLI for handover summaries and search.
- `crates/agent`: the native agent (`NATIVE-AGENT.md`).
- `bins/claude-switch`: the window.
- `bins/claude-switch-headless`: the native agent without a window (`NATIVE-AGENT-HEADLESS.md`).

The window's command line is read by `cli_args`. An unknown option, a stray word or a missing or
unreadable value is refused with a short usage text and exit code 2, so a typo such as `--dmeo`
cannot start the real app in place of the demo. `--help` (also `-h`, `/?`) lists every option,
the testing, diagnostic and internal ones under "Hidden" headings, and exits 0. The text goes to the
console the app was started from, or to a message box when there is none. `compact` is read first
and keeps its own parser.

## Facts this is built on (checked on this computer, 2026-11-26)

**Transcripts.** Every session, CLI or desktop, is one file
`<config dir>/projects/<encoded folder>/<session id>.jsonl`, one JSON object per line. The session id is the
file stem (a UUID). Lines of use:

- most lines carry `"cwd"` (the working folder), `"sessionId"`, `"timestamp"` (ISO), `"entrypoint"`
  (`"claude-desktop"` for a session run by the desktop app, `"cli"` or another word for the terminal),
  `"version"`, `"gitBranch"`;
- `{"type":"custom-title","customTitle":"…"}` and `{"type":"ai-title","aiTitle":"…"}`: the title; the last
  one in the file wins, custom before ai;
- `{"type":"user","message":{"role":"user","content": "…" | [{"type":"text","text":"…"},…]}}`: a prompt;
  the first one that is not `isMeta` and does not start with `<` is the fallback title;
- lines with `"isSidechain":true` and files under a `subagents` folder are not sessions of their own.

Files can be tens of megabytes: the session index reads at most the first 256 KiB and the last
256 KiB. Entries are internal to Claude Code and may change: a line that does not parse, or lacks a
field, is skipped, never an error.

Refreshes reuse parsed transcripts and Desktop records when the open file's identity, size and
precise modification time match; entries no longer visited are evicted. The full scan and row
activity poll check the stamp on the same handle before and after reading. An unstable read is
discarded rather than assigning its parsed result a newer stamp.

**Desktop records.** The desktop app keeps one JSON file per session of its own:
`<desktop data dir>/claude-code-sessions/<account uuid>/<organisation uuid>/local_<uuid>.json` with
`sessionId` (`local_…`), `cliSessionId` (the transcript's id), `cwd`, `title`, `model`, `isArchived`,
`lastActivityAt` (ms), `createdAt` (ms), `priorCliSessionIds` (earlier transcripts of the same desktop
session). The default desktop data dir is `%APPDATA%\Claude`.

**Running sessions.** `<config dir>/sessions/<pid>.json`:
`{"pid":…, "sessionId":"<transcript id>", "cwd":"…", "kind":"interactive", "entrypoint":"claude-desktop"|…,
"hostSessionId":"local_…", "version":"…", "pidDomain":"…", "procStart":"…", "startedAt":…}`. The file can outlive its process (Claude Code leaves it behind when it
ends without cleaning up): a session counts as running only while that pid is alive and its process
started before the record was last written, so a pid the system has since given to another program
does not count (`running::record_pid_state`: the process's start time, on Windows, Linux and macOS;
whether the process exists is checked before reading the record file or its metadata, so a record
of a confirmed-dead pid removed during a scan never leaves a gap, while a live process's record that
vanishes mid-read can still report "could not tell").
Such a record is never a reason to refuse: unreadable or naming no session, it does not leave the
running-session scan incomplete as a record being written does. On Windows, each full scan removes
the records whose `"pidDomain"` matches this machine's (`win32:<lowercase DNS hostname>`, as Claude
Code derives it) and whose process is confirmed gone (and, when the record names another process,
that one too), in configured accounts' own CLI folders only and never following a symbolic link or
junction (`running::remove_ended`): one cleanup per folder at a time under a lock file in Switch's
own state folder (`ended-locks/<hash>.lock`, so nothing is ever written or renamed inside Claude
Code's `sessions` folder). Right before deleting, Switch re-checks that every parent folder down to
`sessions` is still a plain directory, opens the record with `DELETE` access and read-only sharing
(no write or delete sharing, `FILE_FLAG_OPEN_REPARSE_POINT`), re-reads and verifies it is
byte-for-byte identical to the content judged dead through that handle, confirms the process is
still dead and the parents are still plain, and deletes through the same handle via
`SetFileInformationByHandle` with `FileDispositionInfoEx` (`FILE_DISPOSITION_FLAG_DELETE |
FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`), so the path is never resolved again and another open
reader does not leave the name delete-pending for Claude Code; if `FileDispositionInfoEx` fails
(an older Windows, or a filesystem without POSIX delete support such as FAT or some network
shares), Switch drops the handle and keeps the record. If anything differs, lacks a matching
`pidDomain`, or cannot be read, the record is kept. Off Windows (Linux, macOS and others) Switch
does not delete session records at all: ended records are still treated as not running for scans,
Open and account checks. A record whose pid now belongs to another program is kept until that
program ends, and so is any record whose process may still be alive or cannot be read.

**Accounts.**

- CLI: `CLAUDE_CONFIG_DIR=<dir>` gives the CLI its own login (`<dir>/.credentials.json`), its own
  `<dir>/.claude.json` (which holds `oauthAccount` with `accountUuid`, `emailAddress`, `displayName`,
  `organizationName`, `planDisplayName`, and the user-scope `mcpServers`), and its own `projects`,
  `sessions`, `settings.json`, `skills`, `agents`, `plugins`. Without the variable the CLI uses
  `%USERPROFILE%\.claude`, and its `.claude.json` is `%USERPROFILE%\.claude.json` (beside the folder, not
  in it). The Accounts dialog reads these per-account records directly and checks that the credentials
  file exists without opening it (on macOS the login is a Keychain item instead: see MACOS-PORT.md). Usage is a separate path described below. `claude auth login` signs in.
- Desktop: Switch checks Windows' registration of `Claude_pzs8sxrjxfjjc` for the current user and
  its exact `app\Claude.exe` in a Store or developer-signed package, never a development-mode
  registration. A present embedded signature must pass offline Authenticode validation for
  Anthropic, PBC; when absent, trust comes from Windows' signed-package registration. Switch
  starts its verified **package-specific** execution alias, not the inner executable or the
  user-selectable alias on `PATH`. That activates the package with native arguments and the
  explicitly scrubbed child environment. Switch also
  checks the per-user Squirrel install (`%LOCALAPPDATA%\AnthropicClaude\app-<version>\Claude.exe`,
  newest version first) and fixed `Claude` or `AnthropicClaude` folders under Local AppData's
  Programs and Program Files. Standalone executables require an embedded, Windows-trusted
  Authenticode signature from Anthropic, PBC. The desktop launch worker verifies the chosen
  candidate once and holds the checked files through process creation. It does not run the
  `claude:` protocol, an updater, or a shell. A further account passes its own
  `--user-data-dir=<dir>` argument, not a different `CLAUDE_CONFIG_DIR`.
  The Code tab of every copy writes transcripts to `%USERPROFILE%\.claude\projects`.
- `claude --resume <id>` continues a session (it finds it from any folder, but run it in the session's
  folder). `claude --desktop --resume <id>` hands a CLI session to the desktop app and exits: it
  opens `claude://resume?session=<id>` (2.1.332: `rundll32 url.dll,FileProtocolHandler`), and
  Windows' handler for `claude:` links (the package's `windows.protocol`, `Claude.exe -- "%1"`)
  starts the default profile, the first account's. So only the first account resumes in the
  desktop app that way; a further account's desktop app is started as for "Open Desktop as this
  account" (`--user-data-dir=<dir>`) with the link after `--`, which the app opens from its command
  line at start (as it does for its own `ccd` alias) and in that profile's running window
  (`second-instance`). Read from desktop app 7.37095.0 (`app.asar`, `AppxManifest.xml`), not run.
  That launch does not use the account's CLI, so its CLI sign-in is not required (only the desktop
  app's own sign-in in that window, which Switch cannot see).
- **Desktop toast notifications and second instances** (read from desktop app 19.9903.1.0,
  2026-12-14, not run): a toast of a Claude Desktop session is posted by Claude Desktop itself.
  Clicking it from Notification Center can open a second Desktop window when the session belongs to a
  **further account**: Windows starts the package without `--user-data-dir`, so the new process takes
  the default profile. The first account is not affected. Switch cannot fix this: it is not on the
  toast's path, cannot change the package's AppUserModelID, and must keep the accounts' profiles
  apart. It needs a change in Claude Desktop. The whole investigation:
  [DESIGN-HISTORY.md](DESIGN-HISTORY.md#claude-desktops-notifications-and-second-windows).
- The same session open in two places at once loses messages. Never start a session that is running.
- Continuing a copy under another account starts with a cold prompt cache. The first request
  re-reads the whole conversation at full price.

## Accounts in this app

The first account is the one that exists: CLI folder `%USERPROFILE%\.claude`, desktop data dir
`%APPDATA%\Claude`. Each further account gets `%USERPROFILE%\.claude-accounts\<slug>\cli` and
`…\<slug>\desktop`.

A further account **shares** with the first, so nothing has to be kept in step by hand:

- linked into its CLI folder (directory junctions or hard links):
  `projects` (transcripts and memory), `skills`, `agents`, `plugins`, `mcp-servers`,
  `rules`, `CLAUDE.md`, `keybindings.json`;
- copied: `settings.json` and a few `/config` choices of `.claude.json`, by the settings sync
  (`settings_sync`), since Claude Code saves `settings.json` as a new file, which breaks a link;
- the user-scope `mcpServers` of `.claude.json`: shared by the settings sync below. A launch can
  seed a missing secondary file, but only for a sharing account and only with the chosen servers;
- never shared: `.credentials.json`, `oauthAccount`, `sessions`.

A hard-linked file stops being a link when a program saves it by writing a temporary file and renaming
it. Before every launch missing links are provisioned. Existing copies, even identical ones, are left
as conflicts rather than risking loss of a concurrent edit. Since Claude Code 2.1.347 a further account
reads the first one's instructions only through the links of `rules` and `CLAUDE.md`, so Accounts says
that its sessions miss them when one of the two is its own. The dialog checks for the documented line
`@~/.claude/CLAUDE.md` on a worker and counts such a file as linked. Provisioning leaves it untouched.

**The settings sync never spreads an empty file.** A sharing account's `settings.json` that is
missing, empty, white space only or just `{}` has no settings of its own: it never wins, and it is filled with
the winner's copy, or else with the settings as last synced (`settings-sync.json`), before anything
else. The sync also notes which accounts had settings (`present`); a copy from an account that had
none at the last sync (one that just joined, or a file Claude Code made from nothing) is not a
change of the shared settings, so it is replaced by them (backed up) rather than replacing everyone's.
A reset on Switch's settings page is different: Switch knows which key was removed, even when
it was the last one. Switch retries invalid JSON once in case Claude Code was saving the file.
If it still cannot read it, it leaves the file alone. A UTF-8 byte-order mark is kept.

**The user-scope MCP servers are kept the same too.** On the first sync, servers with different
names are kept; for the same name, the master wins. After that Switch compares each list with
what that account last held. If Work removes a server from a nonempty list while Main adds a
different server, both edits survive. For conflicting edits to the same name, the master wins
if it changed that server, otherwise the most recently written file wins. A server's command,
arguments and environment always come from one definition. Project-scope servers stay private.

A missing key, an empty list or a malformed list is not evidence that anyone deleted a server.
With a healthy shared copy, Switch fills the gap; removing the last server in one account does
not remove it elsewhere. A launch cannot seed a list from an old record alone. Shared definitions can
contain local paths, headers and secrets. Sharing copies them intact to the participating
accounts and into Switch's local sync record; use **Keep own** for separate configurations.
Reports do not need server names, commands or values.

**Settings sync reads only bounded regular non-link files and rejects credentials.** Source reads
open regular files without following links or Windows reparse points, read with a byte cap, reject
any file sharing the identity of a `.credentials.json` store, and reject credential-shaped JSON
objects (`claudeAiOauth`, `accessToken`, `refreshToken`, `idToken`, `mcpOAuth`, `oauthAccount`,
`primaryApiKey`, `customApiKeyResponses`) before recording, backing up or distributing `settings.json`.
On Unix, sensitive temporary, seeded and backup files are created `0600`, preserving any more
restrictive existing mode during atomic replacement.

**A change of the master's file runs between two syncs, in turn.** Saving on the Claude Code page
(`settings_sync::set`) and saving `settings.json` on its Advanced page (`cc_config::save`) sync first, write, then
sync again while holding the sync turn and the on-disk lock, so another Switch window cannot
interleave its own sync. Switch also checks the saved sharing choices under the config lock:
a window using an old account list cannot copy a newly private account's settings. The edit
is refused when it could still lose another account's change (`unsafe_to_write`): a sharing
account's file could not be read just now, the first sync could not write the master, or the
master's `settings.json` is still missing or empty while another account has settings. Any other
failure (a read-only file elsewhere, a `.claude.json` that could not be written) does not stop the
change: it is saved, shared where it can be, and the accounts it did not reach are named.

**Pre-launch settings sync runs off the window thread.** Before a GUI launch (including handover
new-tab openings) prepares its command (`launch::*_without_sync`), `launch_profiles.rs` compares a
cheap metadata stamp of the sharing accounts' `settings.json`, `.claude.json` and
`settings-sync.json` (`launch::settings_sync_stamp`) against the last completed sync. Seeding is
tracked separately from the global stamp so a sharing secondary account whose `.claude.json` is
still missing still runs `Intent::Seed` on its first launch after startup sync. When anything
changed or seeding is needed, a background worker runs `launch::sync_settings_for` and refreshes any
changed `LaunchProfile`s in the same job, then continues the launch on wake. A second launch for the
same session, tab, new-session target or sign-in while that worker is running is deduplicated
(`LaunchKey`) so it cannot race the first.

**An account a sync could not write is behind, not changed.** Switch records the decision
*before* copying files. If it cannot read or save that record, it stops. A separate file,
`settings-sync.started`, remembers that a record existed: losing `settings-sync.json` alone
is not a first run either. Restore the record before continuing. Without a backup, reconcile
the account copies by hand before deliberately starting over; removing both files makes Switch
treat the next sync as the first. If Switch stops halfway through, the next sync can retry the unfinished
copies. This includes a preference that had no value before the failed write. An account
that was unreadable when the others changed keeps its earlier base too. An old copy that matches
`behind` (or `behindPrefs` for `.claude.json`) is retried, not treated as an edit. Switch forgets
the account's base when it catches up or leaves sharing.

Once the account holds something else, that is a change made on top of its old settings. It is
joined with the change the account missed (`join_behind`, a three-way merge: the record is the
base), so both survive: each side keeps what only it changed, down to the entries of a setting
that is an object (`permissions.allow`, `env.NAME`, a hook event). Where both changed the same
setting, the account's value stays, as the newer edit, and the sync's report names the account
and the known setting (`kept`), without quoting user-defined keys. The joined settings then go to every account as any change does, the
account itself included. A `/config` choice in `.claude.json` is one value, so there the
account's new value simply wins.

Two or more accounts that each changed their file since the last sync are joined the same way
(2026-12-01 review): the winner (the master's, else the newest) is the base, and what each other
changed is folded in, oldest first, with the record as the common ancestor. A setting both changed
differently keeps the winner's value and is named in `kept` as above.

A `.claude.json` write waits for a later sync if the account has a known live session or its
session scan is incomplete. Switch takes Claude Code's `.claude.json.lock`, reads the file
again, and checks that the keys it plans to change still match the first read. It carries
forward all other keys and the byte-order mark, stages the result, and compares the bytes once
more before renaming it. A newly created file never overwrites one that appeared meanwhile.
This protects writers that honor the lock. A program that ignores it can still rename the file
in the last compare/rename gap; a CLI process not yet visible in the scan can later save an
old in-memory copy. The report names only the files actually written.

**Memory without asking: Claude Code is told where the memory is.** Claude Code keeps a
project's auto-memory in `<config dir>\projects\<project>\memory\*.md`. In a further account that
path goes through the `projects` junction to the first account's folder, and Claude Code 2.1.332
asked at every memory write: "This will modify C:\Users\…\.claude\projects\…\memory\x.md (outside
working directory) via a symlink". What its code does (read in the 2.1.332 binary, 2026-11-29):

- A file tool's write check takes every spelling of the path: the one asked for, and where it
  lands on disk. Claude Code's own rule "auto memory files are allowed for writing" needs every
  spelling to be inside the memory folder. The landing spelling,
  `C:\Users\…\.claude\projects\…`, is not inside `<the further account's folder>\projects\…`, and
  links are only mapped back at a few known roots, not at `projects`. So the rule does not apply.
- The check for sensitive files comes next and stops on the `.claude` folder in the landing
  spelling. It runs before working directories, allow rules and permission modes are looked at, so
  neither `permissions.additionalDirectories` nor a rule such as
  `Write(~/.claude/projects/*/memory/**)` lifts it. (An earlier build of this branch added the
  folder to `additionalDirectories`; the prompt stayed.)
- The memory folder is `<root>\projects\<project>\memory`, and the root is the config folder
  unless the variable `CLAUDE_CODE_REMOTE_MEMORY_DIR` names another one.

So for a session of a further account whose `projects` is a link to the first account's, Switch
sets `CLAUDE_CODE_REMOTE_MEMORY_DIR` to the first account's CLI folder as it is on disk
(`share::memory_root`, `launch::session_launch`). Claude Code then names the same memory files
without the link, and its own rule allows the write, as in the first account. The owner checked
it by hand on 2026-11-29 with `C:\Users\kaank\.claude`: no prompt.

- **Who gets it.** Only a further account whose `projects` is a link, and only when that link's
  real folder is exactly `projects` in the first account's real CLI folder. Claude Code adds
  `projects` to the folder it is given and compares paths as text, so anything else would name
  other files or fail the rule: a `projects` folder of the account's own, a link that leads
  elsewhere, a first account whose `projects` is itself a link to another place, a network share.
  Those get nothing and behave as before. The first account never gets it. The value has no
  `\\?\` prefix.
- **Which launches.** Every Claude Code session Switch starts: new, resume, copy, branch, and
  through those a restored tab, "Continue in another folder" and the handover's new session. Not a
  sign-in, not the tool-less requests for names and summaries (they write no memory), not the
  desktop app, not a shell tab. Switch removes every `CLAUDE_*` variable of its own environment
  from every child, so the variable never reaches a launch it was not set for.
- **A session already running** keeps the environment it was started with: it asks until it is
  started again. A `claude` run by hand in a further account's folder asks too, which is why Chat
  still shows that prompt as a card.
- **The variable is internal to Claude Code.** Its hosted sessions set it; it is not documented and
  may change. With it set and `CLAUDE_CODE_REMOTE` not set, 2.1.332 changes only this:
  - auto-memory is under the named folder, with the same project name (Switch sets no
    `CLAUDE_CODE_PROJECT_DIR_NAME`, the one thing that would name it differently);
  - a subagent's user-scope memory is `<named folder>\agent-memory\`, so a further account shares
    the first account's instead of keeping its own in its CLI folder, and a subagent's local memory
    is `<named folder>\projects\<project>\agent-memory-local\` instead of
    `.claude\agent-memory-local\` in the working folder. Memory a further account's subagents
    wrote to the old places is not read from the new ones;
  - an Edit of a file under the named folder strips trailing spaces from the new text, also in
    Markdown;
  - a file tool call under the named folder first resolves the path (made for a memory folder on
    a network mount; at once on a local disk).

  Nothing of a hosted session switches on: those parts also need `CLAUDE_CODE_REMOTE`.
- **Guarded by the CLI compatibility run.** The script `memory-write`
  (`tools/screen-recorder/scripts`) starts Claude Code with the variable, as Switch sets it for a
  linked account (the value comes from Switch's own rule, through the check's test program), asks
  for a memory file, and fails when the turn ends at a permission prompt or the file is not under
  the named folder. With an account that is not linked, and with an API key, it uses a `.claude`
  folder in the scratch folder, which is the same to Claude Code. If a Claude Code update drops or
  changes the variable, that run says so; until then linked accounts are asked again, and nothing
  else breaks.
- **Nothing in `settings.json`.** Switch no longer adds the linked folder to
  `permissions.additionalDirectories` (it made every project's transcripts a working directory,
  for nothing), and the setting "Memory without asking" is gone. An entry an earlier build or the
  user added is left where it is: Switch never removes it. The records that step kept in
  `settingsShare` (`memoryDirs`, `memoryDirsAdded`, `memoryDirsFaults`, `memoryDirsRemoved`) are
  ignored when the config is read and gone when the sharing is next saved.

Found on this computer and allowed for: the desktop records' folder also holds JSON files that are not
session records (only files with a `cliSessionId` count); `sessions/` also holds `<pid>.<hash>.key`
files (only numeric `<pid>.json` is read); entrypoints seen are `cli`, `sdk-cli`, `sdk-ts` and
`claude-desktop`.

**Duplicate CLI logins and remembered login addresses (`accounts/logins.rs`).** When two or more
accounts have the same live `oauthAccount.accountUuid` (and saved credentials), Switch warns in
three places without reading `.claude.json` on the window thread: each affected entry in the top
bar's account list names the other account(s) and the login email, a closable warning bar under
the title bar names them and offers Sign in and Accounts, and the Accounts dialog shows the warning
above each affected account's **Sign in to CLI** button (highlighted as primary). Whenever a
background scan or launch-profile refresh reads a live `oauthAccount`, Switch remembers only its
non-secret `accountUuid` → `{ email, displayName, account }` mapping in `account-logins.json` inside
its own data folder (never tokens or credentials). Backup discovery parses only a typed
(`accountUuid`, `emailAddress`, `displayName`) projection from regular non-link backup files,
imports only requested missing UUIDs, and fills only missing fields so live data always wins.

## Usage

**Show usage** (Settings → General, on by default) controls both the figures and the credential read.
On demand, a worker reads only `claudeAiOauth.accessToken` and `expiresAt` from each account's
CLI `.credentials.json`. Claude Switch never refreshes, writes or deletes credentials. Expired
tokens are never sent; the window keeps any previous figures and says “Login expired. Open a session in this account to refresh it.”

WinHTTP sends the token as a bearer header only to `https://api.anthropic.com/api/oauth/usage`,
with normal Windows TLS certificate validation, no proxy, no redirects, and a 10-second request
deadline. On Linux the same request goes through ureq on rustls (ring), verified against the
system's certificate store; the proxy variables are ignored, and once usage is turned off or the
deadline passes, a request still connecting is not written. There is no URL override outside
tests. The token lives only for the request; it is not part of app state, error details, logs,
UI, clipboard or storage. Responses are reduced to the fields described below; errors carry only
a kind, never response bodies or headers.

Opening the window, account selector or Accounts page can request a reading if it is at least five
  minutes old. The selected-account usage popup can do the same for that account. The manual Refresh
  button allows a successful reading to be updated after 30 seconds. After a failure both paths wait
  at least five minutes, or 30 minutes for HTTP 429. If the account is not signed in or its local
  login has expired, Refresh and an embedded sign-in tab ending can retry immediately, because
  the previous attempt never sent a request. If a usage read is in flight when the tab ends, Switch
  rechecks after that read finishes; normal HTTP cooldowns still apply. External sign-ins can use
  Refresh. Failure cooldowns are in memory, not shared across
processes or saved on exit. Only [background usage warnings](#background-notices-and-notification-area)
can request a periodic refresh. Turning the setting
off cancels pending work and prevents new credential reads; a request already sent cannot be unsent.
Demo uses synthetic figures and does not read or write the usage cache, open credentials or use the network.

For local debugging, `--usage-shape [account]` makes one request without a window or cache access.
Use the account slug, or omit it for the selected account. It still requires **Show usage** and is
unavailable in demo mode. Stdout contains only member names, JSON types and array lengths; a member
name containing the bearer is redacted. Headers are never printed.
With `--labels`, the diagnostic may also print short simple strings for `kind`, `group`, `severity`,
`key` and `display_name` (up to 40 ASCII letters, digits, spaces, dots, dashes or underscores),
never a string containing the bearer. Without `--labels` no values are printed.

The app uses the nonempty `limits` array in preference to the older named limits. If it has no
usable Session limit, a numeric legacy `five_hour` can fill that gap; if neither has a figure, the
usage panels show Session as not reported. Valid inactive entries are kept: a limit still belongs
in the display even when it is not the one currently binding.
Both 80% usage and non-normal severity trigger the warning colour. “This week by app” shows up
to six named rows, numeric `percent_of_limit` values largest first, followed by named rows without
a figure (`—`, not reported). We interpret the undocumented field as a share of the weekly allowance,
not a share of the usage so far; Switch does not substitute a differently named measure.

`%APPDATA%\claude-switch\usage.json` keeps limit labels, slots, percentages, normalized reset times,
severity, the displayed breakdown, whether paid extra usage is left and the reading time by account. It is replaced via a separate
temporary file and rename. Old readings still load. A failed write leaves the snapshot unsaved and
retries after 5, 10, 20 and 40 seconds; a new reading can start another attempt after that.
The plan name
comes from the existing account status (`oauthAccount.planDisplayName`); there is no renewal date.
The Anthropic endpoint is undocumented and can change or disappear.

A missing settings file is a first run. An existing damaged settings file turns usage off and blocks
ordinary settings writes. **Reset settings** backs up the exact old bytes beside the replacement and
keeps usage off until explicitly enabled. If the file cannot be backed up, reset refuses to replace it.
To restore a backup, close Switch, keep a copy of the replacement, and put the chosen
`config.broken.<pid>.<timestamp>.json` back at the original `config.json` path.
App-owned JSON saves refuse reparse-point destinations and create temporary files exclusively. Marks
compare and replace under a cross-process lock; batch naming refuses unreadable or changed marks and
rechecks the confirmed session selection before reading excerpts.

## The safeguard

Before resuming or carrying a session, the running sessions of every account are read again, including
those in a removed account's remaining CLI folder. A session that is
running anywhere is not started a second time; the app says where it runs (which app, which pid).
Several different sessions on one account at once are fine.

**Open a copy.** The button under the "Open elsewhere" bar and the "Open a copy in CLI" command palette
entry use `launch::fork` (`claude --resume <id> --fork-session`) to continue in a new session. The
desktop app keeps a live process for sessions it has open, even idle ones, so resuming those sessions
is refused. Opening a copy leaves the original alone and is safe without a Desktop hand-over.

**Code Mode sessions** (`code_mode.rs`). In Claude Code's experimental Code Mode Claude writes a script
(`REPL`) that makes the tool calls. Such a session goes on in Code Mode only with
`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`. The background scan reads the newest valid `repl-mode` flag and the
activity poll keeps it current. A branch uses the flag in its own copy at the cut. Switch sets the
variable for that resume, copy or branch only. The desktop app has no Code Mode, so opening there is
refused with the reason. The conversation folds the script into one "Ran code" row and gives each call
it made (`isVirtual`) its own row. `Poll` only waits for the script and needs no row or user action.

**Desktop warning.** When a session is no longer running but the desktop app still lists it, opening
it in the CLI asks first: do not continue it in Desktop while it is open here. If changing accounts
also triggers the cold-cache warning, both warnings appear in one Continue/Cancel dialog, never two.

A cross-process lock covers the final running scan, a durable reservation in
`<appdata>/claude-switch/history.json`, and the start. Resume refuses an incomplete scan, invalid
history, or a failed reservation write. An unsuccessful start restores the previous account entry;
a successful start blocks a second resume for 20 seconds while the running record catches up.
A reservation left by an interrupted process blocks for 60 seconds.

Child CLI programs (including naming and debug shells) and Desktop use one environment rule:
remove `ANTHROPIC_*`, `CLAUDE_*`, and `CLAUDECODE`, case-insensitively. This includes API/OAuth
tokens, provider flags, base URLs, session/account IDs and the parent's `CLAUDE_CONFIG_DIR`.
On Linux the AppImage runtime's own variables (`APPIMAGE`, `APPDIR`, `ARGV0`, `OWD`) go too.
The Claude variables Switch sets back are `CLAUDE_CONFIG_DIR` for a secondary CLI account, and
for a session of one whose `projects` is a link to the first account's also
`CLAUDE_CODE_REMOTE_MEMORY_DIR` (see "Memory without asking");
primary and direct Desktop launches receive neither. A session Switch starts can also get
`CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP` (**Keep background commands running**, on by default),
`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN` (the classic renderer), and in JSON mode the variables for
file checkpointing and prompt suggestions. `--shell` and `--type` are debug-build
switches; delayed input belongs only to the tab that switch opened.

Desktop resume runs out of sight on a worker. The window shows pending until the CLI returns (or,
for a further account, the desktop app's process has started), then its diagnostic on failure or a
timeout after 30 seconds. The desktop app gives no answer once it has the link, so success only says
that it was asked to open the session ("Asked the desktop app to open … as <account>"), never that
it did; the session stays reserved as just launched (20 seconds) either way, so a second open does
not race a window that may still be opening it. A profile may exist outside the current account
list, so Switch does not claim to know which profile received it.

## What a launch is

One value, `Launch`, says program, arguments, folder and environment. The window decides where it runs:
an embedded terminal tab (`mdshared-pty` + `mdshared-term`), an external terminal window, or a detached
process (the desktop app). Reading the account status does not launch Claude.
Resume and fork require UUID transcript IDs. Embedded, external, Desktop handoff and naming
launches resolve an absolute native `.exe` before starting; batch-only CLI installations are refused.
External terminals use a new console and pass the directory separately. There is no `cmd /c start`
or Windows Terminal delegation. Account directory junctions use a Windows filesystem call, not a
shell. Explorer Reveal uses the same environment scrub as other direct launches. User-requested
document, image and URL opens use OS associations; Switch does not control their environments.
Opening a working folder in Explorer, a `codex:` link in the ChatGPT app, and every user-requested
document, picture or web link (`open_file`, `open_temp_file`, `open_url`) run on a short-lived
thread (`shell_open.rs`, COM apartment-threaded on Windows, one per target, at most four waiting)
rather than calling `ShellExecuteW` on the window thread, which waits on Explorer and froze the
window once (2026-12-13). The cheap checks (allowed extension, existing file, `http://`/`https://`
scheme) and immediate refusals stay on the window thread, and a refusal by the shell is shown when
it arrives, in its own error bar (three lines, then “and N more”, with Copy for all of them) that
never replaces another bar and stays until closed. Exported temporary pictures are removed if
queuing or the shell fails.
The call is `ShellExecuteExW` with `SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI` (the thread ends right after the call and has no owner window).
NOASYNC does not cover a `codex:` link: the shell hands it to the app and does not wait, so a success means the shell accepted the link, not that the ChatGPT app opened a chat.
This was not checked against a cold and a running ChatGPT app. A change in behaviour: before, an immediate shell refusal of the ChatGPT link kept the handover preview open;
now the call is queued, the preview closes and the handover is marked opened (as before), and a refusal is reported later with the saved handover file named, so it can be started again from there.
Offering a refused handover again after a restart is deferred (TODO.md).

**New session.** The toolbar button asks for a folder and account first. It starts with the selected
session's folder (or home when none is selected) and the current account. Start or Enter checks on a
worker that the folder exists; for a missing one typed as a full path under an existing folder it
offers to create it, and the next Start does. A relative path resolves against the folder the picker
shows. Cancel or Escape closes the dialog without starting anything. New Codex and native
agent tabs use the same dialog with that kind selected: Codex needs only the folder, Native also a
model. While Settings › Chat talks to Claude Code through the terminal, the Claude options hold
**Open in JSON mode** (for this opening only), a tick box under CLI and Desktop, off each time the
dialog opens; see "Open in JSON mode, once".

**Recent folders.** A scrolling list under the folder field (8 rows, fewer in a low window) whose rows
fill the field: the folder's last component, the path above it muted, and its last activity; the
tooltip is the full path.

- *Which:* the folders of sessions that are not archived here, not archived in the Desktop app
  (unless that setting shows them) and not hidden, by themselves or by their folder; **Show hidden**
  does not bring them back. Worker sessions count only while **Show sessions started by tools** is
  on, as in the list.
- *Not temporary:* nothing at or under `%TEMP%`, `%TMP%`, `%LOCALAPPDATA%\Temp`, `%SystemRoot%\Temp`
  or the system's temporary folder (Claude Code's scratchpads are under these). Compared by name,
  with Switch's own environment; a relative value or a drive root is ignored.
- *Not a worktree:* the first `.git` at or above the folder is not a file pointing into a
  `worktrees` directory. Main checkouts and submodules stay. Only that file is read, so a worktree
  whose main repository has gone is left out too. As for Projects, network and redirected
  (junction, `subst`) paths are not probed, so a worktree there is listed.
- Temporary folders and worktrees are only left out of the list: typing one or choosing it with
  Browse works as for any folder.
- *One row per folder:* spellings that differ in case, separators (`/`, doubled, trailing), `.`
  components or the `\\?\` prefix are one, shown as its newest session spells it. Nothing is
  resolved on disk (junctions and 8.3 names stay apart). Newest activity first.
- *Existing only:* a worker looks (for existence and worktrees) after every scan and again when the
  dialog opens; the dialog shows what the last look found and updates when the new one ends, so
  opening waits for no disk or network path. Start still checks the folder itself. The demo's folders
  count as existing, plain folders.
- *Filter:* typing in the folder field narrows the list to paths holding every word, newest first,
  or, when none does, to fuzzy matches, best first. The prefilled, picked or browsed folder filters
  nothing. At most 200 rows show; the filter searches all folders.
- *Keys:* ↑, ↓, Page Up and Page Down in the field move into the list, where Home and End work too
  (in the field they move the caret). Enter picks the highlighted folder; the next Enter starts. Text
  with no `\`, `/` or `:` highlights its first match as it is typed; a typed path highlights nothing,
  so Enter starts there. Tab goes through what is shown: folder, Browse, session kind, account (or
  Native's model), CLI or Desktop, the two tick boxes, Cancel, Start.

## Workers

The owner's bridge (`claude-workers`) runs Claude Code workers with `claude -p`. A setting here says
which account they use; it is written to `%USERPROFILE%\.config\claude-workers\workers.json` as the
top-level keys `claudeAccounts` (the CLI folders) and `claudeWorkersUse` (`"same"`, `"other"`, or one of
the folders). The bridge reads them.

### Worker details in a chat

Open Agents in a Claude or native chat, open a worker's box and choose its page (**Output** or **Open**). The chat stays selected while the
output and job facts are open. Back or Escape returns to the conversation. On a wide window
the facts and usage sit beside the output. Narrow windows stack them. A hidden native chat
continues checking running jobs so a finished job stops blocking restart. While a read is in
flight, a new status uses the last completed snapshot. **Agents › Other jobs** in the main menu lists
the jobs without a row in the chat; the side panels have no button for it (owner, 2026-12-25).

A native subagent has its page here too (`worker_details/agent_view.rs`): the same facts, buttons and
usage table, from what the chat knows of it. Its usage is the sum of its own model calls since its latest
start in this window (`subagents::ChildWork`), with a cost only when every call has a price. Nothing is
read from disk for it, and there are no session or branch columns. While it runs the page shows the end of its
latest text (1,200 characters), with "…" where it is cut; the transcript has all of it. The text reaches the
window at most four times a second, and its last piece always does (`subagents/live.rs`).

**A message to a running job** (`bridge::message`, `worker_details/message.rs`) takes the route one bridge
instance uses to reach a job of another. Switch writes `<job>.<uuid>.message` in the job's state folder with
`{instance, deadline, text}`. The instance that runs the job looks for such files every second, hands
the text to its worker and replaces the file with `{reply: [text, error?]}`. Switch waits up to 15 seconds
on a worker thread and removes the file. Only a job whose state says `messageRelay: true`, names its
instance and is not `standalone` gets a message box. The folder is checked again before the write, as for
Stop. The bridge sets its error flag also when a worker did not confirm in time, so the flag alone does
not mean that nothing arrived. Only the answers it gives before the text goes to the worker (the list
`BEFORE`, checked in the JavaScript and the Rust bridge) are **Not sent** with **Retry**. Every other error,
an ended job and no answer in time are **Not confirmed**: the line says that the worker may have got it, and the
button stays **Send**. Both keep the draft. After a sent one, what was typed meanwhile stays without the
text that went out, in a field of its own, so an undo does not bring it back. This is the bridge's own
protocol, not a published one: if the bridge changes it, messages end as not confirmed.

The bridge's server instances share a state folder, `%TEMP%\claude-workers` (Node's `os.tmpdir()`:
`TEMP`, then `TMP`), unless the MCP entry that starts one sets `WORKERS_STATE_DIR` in its
environment: OpenCode's `cliworkers` server runs the native `workers-bridge.exe` with
`~/.config/opencode/worker-bridge/state` (2026-12-18). Switch reads every folder the configs name
besides the default (`bridge::folders`, `bridge_folders.rs`): OpenCode's `config.json`,
`opencode.json` and `opencode.jsonc` (`mcp.<name>.environment` or `mcp.servers.<name>.environment`; `$XDG_CONFIG_HOME`
or `~/.config`, and the file `OPENCODE_CONFIG` names), each account's `.claude.json` (`mcpServers`
and each project's `mcpServers`, `env`) and the `.mcp.json` of the folders open in Claude tabs (not
other tabs), there only for the servers the tab's account approved for that folder
(`enabledMcpjsonServers` in its `.claude.json`, minus `disabledMcpjsonServers`; an approval kept
only in a settings file is missed rather than an unapproved server taken), so a cloned repository
cannot point Switch at a folder of its own. Only the `WORKERS_STATE_DIR` value is taken, and only a
folder on a local drive (`bridge::folders::local_dir`: `C:\…`, never `\\host\share`, `\\?\…` or
`\\.\…`, no `..`; an absolute path elsewhere, never `//host/…`), else one under `~`; `{env:NAME}` and
`${NAME}` in it are expanded from Switch's environment (one that is not set drops the folder). The
configs are looked at at most once a second, read again only when a file's size or time changed
(read and parsed outside the shared lock; JSONC only for OpenCode's), and only read; a config that
exists but does not parse keeps its last folders. Stop acts only in a folder that passed these
rules and is still named. Native project servers approved in the active session can supply local state
folders too. The link to a job never grants access to a folder. Switch checks the folder again
before Stop and uses the bridge's process and owner checks. A job is identified by folder
and id. A link with only an id cannot select between two matching jobs.

- **The jobs.** Each job is `<id>.json` (`job_<base36>_<n>[-label]`, the bridge's own name check),
  which the bridge replaces whole, and `<id>.jsonl`, the worker's raw events, which only grow. A
  state file is read whole up to 1 MiB and parsed again only when its size or modification time
  changed (`bridge::Scanner`); its fields are listed in the module. The details show the label (else the id),
  worker, model and effort (the state file's `effort` when present — shown as `<effort> (default)`
  when the bridge also writes `effortDefault: true` for a runner default, otherwise as is — else
  the worker's `effort` in `workers.json`, else the runner's known default such as `high (default)`
  for Antigravity Neon or `medium (default)` for other Antigravity models, else `default`), folder,
  running time and last
  tool (the call in flight while one runs). A job
  whose file says queued or running but whose `owner` pid has exited, or now belongs to a process
  created after the job, is **Owner gone** (the bridge's "lost"); its time stops at its last save.
  The folder and the shown output are read off the window's thread once a second while the tab
  shows, on the same feed timer as the Sessions details' conversation.
- **The output** of the selected job is the tail of its `<id>.jsonl` (`bridge::log::Tail`).
  The initial window covers the last 256 KiB. The reader scans back to the start of the record
  crossing that boundary and farther if it needs earlier records to show eight complete lines.
  It looks back up to one more 4 MiB line and its delimiter, in 64 KiB chunks. It decodes the
  window and subsequent appends at most 1 MiB at a time. A line over 4 MiB is skipped, an entry
  keeps at most 8 KiB of text and at most 2 000 history entries are kept. A file that shrank or was
  replaced is read again from its tail. An ended job's last complete record can omit its newline.
  The first recognizable complete event identifies the
  format. For a large file the reader also checks complete opening records in the first 8 KiB.
  Unknown records are skipped. A `system` record counts as Claude Code's only with its
  `subtype`, a `result` only with its `subtype` or `is_error`. Once the format is known, a line
  that reads as another format is skipped, not taken as the stream's (review C6, 2026-12-03: one
  stray record, such as an `error` line shaped like Codex's, blanked a worker's whole output).
  When lines of one other format, at least three and more than twice those of the format first
  chosen, follow its lines with none of its own between (the first line was the stray), the
  stream is read again from its start in that format, which is kept from then on; a few strays
  early on, or strays between its own lines, never take a stream over (review round 2, H4: one
  OpenCode line and then two Codex-shaped ones made it Codex for good). A skipped line that reads
  as an error in its own format is still shown, as that format reads it. An `error` record with
  an `error` object is OpenCode's even with a top-level `message` beside it. Only then does a stream with more than eight lines of another format, and more of them
  than of its own, count as mixed and clear the output. Mixed and
  unrecognized streams show **No readable output.** An empty log, a partial line or a known stream still waiting for its
  first displayable event shows **No output yet.** once the reader catches up. While more bytes
  are waiting, an empty pane continues to show **Reading…**
  OpenCode's `run --format json` events (`text`, `reasoning`, `tool_use` with `part.state`, `error`) and Claude
  Code's `stream-json` messages (`system` init and retries, `assistant` text, thinking and tool
  calls, failed `tool_result`s, `result`) are shown as answer text, quiet tool lines and warnings.
  Codex's `exec --json` items show agent messages and reasoning summaries. A command appears once
  on completion, with the shell wrapper removed and the exit code or **Declined** status. The
  preview keeps the last 300 characters of output after collapsing whitespace. A leading ellipsis
  marks omitted text. Messages and previews strip terminal escapes. Messages preserve paragraphs
  and list indentation, normalize CRLF and CR to LF, and map other controls to spaces.
  Command and MCP call starts seen in the tail are tracked by item ID. Below the history, each
  pending call shows **Running** while the job is live and **Did not finish** when it ends or
  loses its owner. The latest pending plan follows, with each step's current state and an
  unfinished marker if the job stops. A matching completion replaces the pending rows with
  the result in the history. The reader keeps up to 2 000 pending calls and 2 000 plan steps.
  Each file change gets an **Edited** line with its path and kind. Searches and errors have
  their own lines. Warnings about ignored unrecognized configuration
  settings are skipped. Thread and turn boundaries are quiet, like OpenCode's step boundaries.
  Antigravity's `agy --output-format stream-json` logs are recognized by provider-specific `init`,
  `step_update` or `result` records. Response deltas are joined by step index and shown as they
  arrive. Active tools show their name and path or command below the history. Read steps include
  their line range. Finished tools move into the history, with nonzero command exits shown as
  errors and short output tails where available. A matching tool completion header can still
  finish a call when the full line is over 4 MiB. The PowerShell `InitializeDefaultDrives`
  startup warning is skipped. Waiting and running results keep tools active. A turn's final
  answer appears once when it matches the last streamed message.
  The output follows its end until scrolled back; the details around it scroll when the window is
  too short for both.
- **Usage** reads the selected job's log from byte zero independently of the output pane. A background
  reader works in 1 MiB steps, then reads related jobs, including older jobs.
  Jobs are identified by state folder and ID. Switch keeps up to 2,000 recent job records in
  `worker-usage.json` under its own settings folder. This lets it retain counts after the bridge clears old
  logs. A changed stream identity, length or modification time invalidates a finished count. The ledger
  holds counts and job metadata. It stores no prompts or answer text.
  - Codex app-server reports give the change in a session balance during turns the job started. The
    opening balance on resume belongs to the earlier work. Repeated balances add nothing. The reader
    records each turn's contribution under a digest of its thread and turn IDs so replayed turns count
    once across jobs. When the counter falls or lacks a baseline, the last request is a fallback and
    the result is marked uncertain. The counter excludes Codex compaction requests. Each sub-agent is a
    thread with a counter of its own, counted the same way and added to the job. A line over 4 MB is
    not read; it marks the count uncertain only when its first fields do not rule out a usage report.
  - Antigravity step updates replace earlier counts for the same step. OpenCode step completions count
    once per part. Unsupported logs leave blanks. Reasoning is included in output. A session uses its
    reported balance when consistent with known jobs, otherwise Switch shows their sum and indicates
    disagreement. A branch counts the known jobs in that repository and branch lifetime. Switch reads
    the checkout's local Git history without starting Git. Missing history, detached HEAD and a
    `.claude/worktrees` folder that lost its `.git` leave the branch column blank. The ledger records the
    worktree and starting revision where known. Begin a job's label with `task:tiles`, for example, to
    see the total for that tag across working folders.
  - From 200,000 input tokens in the last request, a completed session offers **Copy to continue** and
    **Copy a fresh brief**. The hint includes cache share. Stopped work, incomplete counters, compaction
    since that request or a later job in the same session suppress it. Copying leaves the session alone.
- **Reviews and fixes** groups findings only when the reviewer's reply explicitly names the change ID
  in the copied brief. The last `REVIEW` or `CHECK` block supplies the revision range, findings and
  evidence. A check refers to findings by number. Missing findings stay open, incomplete replies cannot
  close them, and a later check can reopen one. Switch flags gaps in reviewed commits and suggests
  resolving disagreement after two unsuccessful checks. A clean list grants no permission to merge.
  The private `worker-reviews.json` keeps recent changes together, including reviewer session IDs and
  the structured findings. Both files use locked updates shared by windows. One that is damaged is left
  as it is and named under Usage. The keys of open tabs and all keys saved in Settings are taken out of
  the findings first. While the saved ones cannot be read, a new list is not kept. A list read again never
  shows what the saved one hides.
- **Settings › Workers** suggests effort and a worker for a routine build or review. It uses the existing
  Claude reading for a known account and, for Codex and Antigravity, the newest reading in the
  `quota.json` of the bridge's state folders.
  An expired window no longer applies. A reading over an hour old cannot establish spare capacity.
  With no reading, an optional estimate lasts until the page is reopened. At 60%, 80% and 95% used,
  the suggestions are to finish open work, run one job at a time or hold new jobs. These are local
  guidelines. The suggestions never request a reading, contact a server, launch a worker or switch accounts.
- **Stop…** (after a confirm whose Enter is Cancel): carries the confirmed job id, `owner` pid,
  `childPid` and worker process start time through the confirmation dialog; reads the job's file
  again (bounded, single non-link regular-file handle, as for scans and log reads), and refuses
  plainly unless it says running and still names that same owner, worker pid and start time (asking
  the user to confirm again if any changed). The bridge records no start time for its
  worker, so the pid is taken for the job's only while Windows knows it as a child of the job's
  `owner` (Windows keeps a process's parent pid after the parent exits) created between the job's
  start and its last save (2 s of slack each way); the snapshot is taken while a handle to it is
  held, so the pid cannot change hands between the check and the end. Only a process of Switch's
  own user is ended, and, when Switch runs elevated, only one that does not: the job file lies in
  the user's temporary folder, so an elevated Switch must not end for it what the user could not.
  The worker is ended first, so it starts nothing more, then what ran under it, round by round
  until a round finds nothing new (at most 64 rounds, 512 processes). Every process ended stays
  held open to the end, so the pids that name parents in later snapshots cannot change hands. A
  process under one is taken only when it was created no later than the snapshot that found it
  (a pid given out again after the snapshot is newer) and no earlier than its parent (a stale
  parent pid), and still names that parent in a snapshot taken after it was opened. Switch
  itself, and everything under it (a worker that ran `cargo run` on Switch), is never ended. The
  job file's texts are drawn as one line without control characters (the folder at most 1 024
  characters, the others 200). A queued job has no process: only the bridge
  (`cancel`) can take it out of its queue, and the tab says so. With its owner there, the
  bridge sees the worker end and marks the job; with the owner gone the file keeps saying running.

## Terminal tabs

With the setting "Open CLI sessions in a tab of this window" on (the default), a launch that needs a
terminal (`Place::Terminal`: resume or start a CLI session, sign in) opens a tab of the window instead of
an external terminal; detached launches (the desktop app) are unchanged, and the demo starts nothing. A
strip under the top bar shows the tabs; with no terminal tab it is hidden and the window is as before.

Claude tabs show an asterisk in the account colour. A running turn pulses through five shapes.
The stream session supplies its own turn, the visible Chat uses its send gate, and the terminal and
background Chat use the verified transcript sampled by attention. Even with notifications off,
a running Claude terminal checks its verified transcript every five seconds. One shared worker
checks size and modification time and reads only changed files. A resting prompt clears stale
activity even if Claude restored the text.
After a turn, the mark keeps turning while the session has background work open (`Tab::busy`).
A Claude terminal tab counts what the chat side panel lists from its records (`goal::mark_background`):
a background shell or monitor, a subagent, an MCP task or a launch that has not reported, each only
while the Claude Code the tab runs can still report it. An unfinished task from before a resume or
a restart still holds sleep and the goal (`goal::background_hold`), but never turns the star. A
JSON tab counts its process's own background tasks, live. A native tab counts what its side
panel lists as running. Background work only looks different at a glance (decided
2026-12-18): the star turns at half the pace (3 s a cycle) with half the pulse, its ink on average
as strong as the idle star's; the sphere's lights move at half the pace at half the strength. While
every moving mark is background work's, the timer steps every 150 ms. Its tooltip says "Background
work runs". A sleeping or ended tab never turns. Nothing new is read per frame: a hidden Claude
terminal tab whose mark turns reads its records every three seconds (otherwise every 30; not while
the window is minimized), so a job a turn started is known when the turn ends, and its end soon
after.
The waiting badge and goal ring remain independent. One 50 ms timer batches moving marks into
one draw clipped to their individual squares. That draw preserves other animation regions,
including the terminal cursor row. An overlay covering the strip pauses the timer until the
strip is clear. Reduced motion holds a lit sphere or a full
six-lobed star, distinct from the thin idle star; background work holds a smaller one, and a sphere
lit half as much. A native tab shows Scout, the native agent's own animated icon (`scout_icon.rs`).

- **The first tab** is "Sessions": the list and the details, always there, never closed.
- **A terminal tab** holds the program in a pseudo-terminal (`mdshared-pty`, ConPTY), its screen with
  10 000 lines of scrollback (`mdshared-term`), drawn by the toolkit's `termview` in the mono face at
  13 logical px by default; the view's scroll offset and selection; its title (the launch's label, replaced by the title the
  program sets); the account's colour on the asterisk; for a session, the session id and account slug. The grid
  fills the client area under the strip; every layout change resizes the screen and the pseudo-terminal.
- **When the program ends** the tab stays, showing its launch label with ` (ended)` in the strip and a
  last line `[ended with code N - press Enter to close]`; Enter or the close button closes it.
- **Keys** go to the program while a terminal tab is shown, as an xterm sends them. The window keeps
  Ctrl+Tab and Ctrl+Shift+Tab (next and previous tab), Ctrl+Shift+W (close the tab), Ctrl+Shift+T
  (New terminal), Ctrl+Shift+K (the command palette; Ctrl+K is the
  program's), Ctrl+Shift+C and Ctrl+V / Ctrl+Shift+V (copy, paste; Ctrl+C copies only while something is
  selected) and Shift+Page Up/Down (scroll back). Shift+Enter alone sends `CSI 13;2u` only when
  Switch launched Claude Code in the tab, identified by the executable's filename, not its title
  or transcript, and only while Claude Code is what the screen shows: on the main screen (its
  classic view), or on the alternate screen while the cursor is in its input box (a `❯` row between
  solid rules, which its full-screen view draws there too). The box's top is the nearest rule with a
  `❯` row under it, so rule lines in a draft do not end it; a draft taller than the screen is known
  by Claude Code's mode line under a rule below the cursor. In doubt inside such a box Shift+Enter
  stays Claude Code's, since a plain Return would submit the unfinished draft. Any other program on the alternate
  screen, such as an editor Claude Code opened, gets the classic Return. Shells and other programs
  keep the classic Return encoding; this is not full kitty keyboard negotiation. A middle click on a tab closes it.
- **Mouse**: the terminal uses the arrow pointer. Drag selects (double click a word, triple click a
  line, Alt a block); the drag requests a redraw only when the selected cells change. Releasing the
  mouse does not copy. Right-click copies and clears the selection, or pastes when there is none.
  A selection with no text clears without a clipboard read or write.
  A program tracking the mouse gets the clicks and drags instead, unless Shift is held at the
  press. Use Shift+drag and Shift+right-click to select and copy or paste in that case. As in
  Windows Terminal, Shift+right-click copies stream selections as one line; keyboard copy keeps
  the line breaks. A right-click paste in the Chat drawer goes to the terminal, not the composer,
  and uses the same safety checks as keyboard paste.
  The wheel scrolls the scrollback 3 lines a notch, is reported to a program that asked for the
  mouse, and is arrow keys on the alternate screen of one that did not. Shift keeps the wheel
  local. The window chooses the pointer from the current frame's hit map, including when a tab or
  overlay changes under a stationary pointer. Leaving the client resets it to an arrow; the host
  still supplies native resize cursors at window edges. Only the front layer receives hover while
  a menu, dialog or command palette is open.

**The safeguard, for tabs.** A session open in a tab counts as running at once, before any
`sessions/<pid>.json` says so: opening it again shows its running tab ("Already open in a tab"), and the list
shows it as running in this app. Closing a tab whose program runs asks first; closing the window with
running tabs asks once for all of them. Dropping a tab's pseudo-terminal ends its program.

The command palette's query supports drag selection, edge scrolling, triple-click and its own
right-click edit menu. Losing focus cancels held controls, including a split terminal's
selection or divider and the Sessions details reader's scrollbar, without clicking anything.
An answer field that disappears when its question card changes also gives up the drag.

**OpenCode tabs** were removed on 2026-12-23. What became of them, and of saved ones, is in
[OpenCode tabs](OPENCODE-CHAT.md).

**Native tabs.** **New native agent tab…** (marked experimental) in the same menu and the palette
opens Switch's own agent in a folder, with no Claude account; see [Native agent](NATIVE-AGENT.md).
Its row in `terminal-tabs.json` is `"kind": "native"`.

**Plain terminal tabs.** Ctrl+Shift+T and the palette's **New shell tab** open **New terminal**.
Choose a profile and a folder; the selected session's folder is prefilled when it still exists,
otherwise the starting folder is home. The window shows the initial tab name. Windows offers the
installed PowerShells, Command Prompt, Git Bash and registered WSL distributions; Unix offers
the system shell and installed login shells. Discovery and the terminal launch run in the
background. **Change default…** opens a separate choice with **Save default** and a way back to
the automatic shell. Opening another profile once does not write this preference. Plain tabs keep
no session ID or Claude account, and inherit no Claude session variables.

**Codex tabs.** The palette's **New Codex tab…** opens **New session** with Codex selected, and
starts the owner's normal Codex CLI there
(`codex_open.rs`): `codex_program` (native `codex` on the path, or the native binary of an npm
install whose `codex.cmd` is on the path), the plain shell's sanitized environment and no Codex
overrides, so the owner's own config applies, run as `codex --cd <folder>` with the same absolute
folder as the process folder (a relative path typed in the picker resolves against the folder the
picker shows, or is refused with "Type a full path." when none is shown, so it is never resolved
against Switch's launch directory or applied twice by Codex). Folder validation, missing-folder
probes and confirmed folder creation in the picker, `Offers::detect` for handover reviews, and
checking the folder, finding `codex` and spawning its terminal (`codex_open::Opening`) all run on
background threads so a hanging network share or slow `PATH` search cannot hold the window. Finished
openings are collected with `Job::take` first, drain any early PTY output and post `Msg::Term` on
attach, and take focus only when the user has not switched tabs or started a newer opening since
(otherwise they attach in the background). Choosing **Codex** in Review handover opens the same
kind of tab in the source session's folder, beside the source's tab, with the note (or the request
to read the saved file, as for Claude Code) after `--`, so a note that starts like an option is
never read as one; the handover is marked opened only once the tab attaches, and a spawn failure
returns the handover to review with the error while leaving it offered at startup.
The tab is labelled “Codex · <folder>”, shows a terminal glyph (`Tab::codex`) and
keeps its folder in `Tab::folder`; like a shell tab it has no session id, account or pane,
so it is never a list row and gets no Chat, Session view, live-record matching, send gate, usage or
handover. A Codex tab is not saved in `terminal-tabs.json` and does not reopen at startup, as a
shell tab: `codex resume --last` cannot tell apart two Codex tabs in the same folder, so restoring
tabs that way could attach both to the same session or the wrong one. Codex keeps its own sessions;
`codex resume` in the tab finds them.

**Find in a terminal.** Ctrl+Shift+F while the terminal has the keyboard (Windows Terminal's key;
Ctrl+F stays the program's), "Find in terminal" in the palette or "Find…" in the tab's menu opens a
bar at the top right of the terminal shown, the drawer's in Chat while the drawer has the keyboard.
Elsewhere in Chat all three (and Command+F on a Mac) open the same bar over the conversation instead
(`view/ui/find.rs`): it searches the loaded rows as they are shown, marks the matches and scrolls the
current one into view, and Escape gives the keyboard back to where it was.
Each terminal keeps its own bar (`Term::find`, `termfind.rs`). The search reads every line the screen
keeps, from the oldest scrollback line to the bottom row (`Screen::first_line`..`end_line`,
`line_at`), joins rows a wrap continued into one line, and matches characters case-insensitively
unless Aa is on; matches do not overlap and trailing blanks never match. A new query, the case
setting or a resize (which rewraps) searches everything again. Output only searches from the logical
line that held the screen's old top row down: lines already in the scrollback are never rewritten,
so their matches are kept (less any lines dropped or cleared). That happens at the wake that brought
the output, not while painting (`Term::changes` counts output and resizes). A new query picks the last match that starts above the bottom of the view (a
search upwards, as Windows Terminal's default) and scrolls it into the middle when it is not
shown; new output keeps the current match without scrolling. Enter, ↑ and F3 go up (older),
Shift+Enter, ↓ and Shift+F3 down, both round from the ends; the count reads "N of M" with matches
numbered top to bottom. The marks are blended over the drawn grid in the palette's `find_mark` and
`find_current` at the Markdown viewer's alphas, so termview's own colours, selection and cursor are
untouched. While the bar has the keyboard, keys go to its box (the window's shortcuts still work)
and the cursor is drawn unfocused; a press on the grid gives the keyboard back to the program and
leaves the bar open; Escape or its × closes it. A pane that loses the keyboard also takes it from
its bar (still open), so coming back to the pane types into the program.

Beside Aa are two more toggles: whole word ("ab" over a bar, Alt+W), where a match needs no letter,
digit or underscore just before or after it, and regular expression (".*", Alt+R), compiled with
`regex-automata`'s meta engine (already in the build through syntect; its syntax, Unicode classes,
case-insensitive unless Aa). A match marks whole characters, as the reader sees them: a letter with
its accents, a whole joined emoji. An accented letter is the same written in one piece or in two
(text and query are composed; a query that starts with an accent finds the accent alone), and an
emoji made of a digit or letter (`1️⃣`, `ℹ️`) is no word character. This holds alike in terminals and
conversations, with and without a pattern; a `\b` in the user's own pattern stays the engine's. A pattern is
compiled once per query and options; matches of nothing are skipped. One that does not compile
finds nothing, says "Invalid pattern" in the danger colour and edges the bar in it, until the text
or the toggle changes. It is compiled on the window thread, so the builder has explicit limits well
under the crate's defaults (NFA 1 MiB, one-pass 256 KiB, full DFA 40 KiB and 30 states, lazy DFA
cache 1 MiB, nesting 64); a pattern past a size limit (such as `\w{1000}`, megabytes of Unicode
automaton) is refused at once and shows the same state, worded "Pattern too large". The Alt keys work only while the box has the keyboard. The box is a text
field of `fieldmouse` like the others (`FieldId::TermFind`, its own hit target inside the card):
press places the caret, drag, double and triple click select, the I-beam shows over it, and a
right click opens Cut, Copy, Paste, Select all; an edit through that menu finds again.

**Panes.** A tab can be split into up to four panes (`panes.rs`), as a small tree: each split is
side by side ("Split right", a vertical divider) or stacked ("Split down"), half and half at first,
and divides the focused pane. The commands are in the tab's menu and the palette (with "Close pane"
and "Next pane"). There are no keys for them, by the owner's choice (no new shortcuts,
2026-11-28); Windows Terminal's Alt+Shift+plus/minus and Alt+arrows would also be taken from the
programs. Pane 0 is the tab's own terminal (`Tab::term`): Chat, the session
view, attention, the send gate, identity, saved tabs and the safeguard keep reading only it. A new
pane is a plain shell (`launch::shell`, the same sanitized environment as a shell tab) started in
the tab's launch folder (`Tab::folder`), else its session's, else its chat's folder, else the
home folder; never a second Claude Code on the session. It starts at about the half it will get
and every pane is then fitted to its own rectangle on each layout, so a split or a divider drag
resizes only the programs it divides. Keys, paste, dropped files, the mouse and find go to the
focused pane; a press on another pane focuses it first (the programs that asked are told of the
focus change), the wheel over an unfocused pane scrolls its scrollback without focusing it. A
drag selects only in the pane it started in: past that pane's edge (over the divider, another pane,
or out of the window) it takes the nearest cell of its own grid (`View::point_at` clamps), and the
keyboard stays where it was. A pane that loses the keyboard drops its selection, so a tab shows one
selection, the one Ctrl+Shift+C and right-click act on. The
focused pane has a 1 px edge between the theme's line and accent colours; unfocused panes draw the
hollow cursor. The 6 px gap between panes holds a 1 px line, accent while hovered or dragged; it
is dragged with a resize cursor and keeps 60 px for either side. An ended pane shows its end line
and closes on Enter; Enter on the ended tab's own pane is "Close" of the tab, which asks while
another pane's program runs. Only keys for pane 0 count as input to Claude's terminal for Chat (its
send gate and card keys); a shell pane's do not. Switching to Chat's layout while a shell pane has
the keyboard moves it to pane 0 (the drawer opens on Claude's terminal), and back again, telling
the programs that asked. "Close pane" asks first while the pane's program runs. The tab's own pane
never closes alone, since Chat would be left without its terminal: with other panes open, "Close
pane" on it always asks "Close the whole tab?" (naming how many other panes go with it, running
or not), and OK closes the tab as Close does; with no other pane it is "Close" of the tab, asking
as before. Promoting a shell to be the tab's pane was not done: the tab's label, session, account,
Chat and the safeguard all describe the program it was opened for. Closing the tab or the window counts the
panes' programs as running. Splitting waits for the terminal layout; Chat's layout shows the
panes one at a time in its drawer (below). A split tab's row in `terminal-tabs.json` (Claude tabs; plain shell
tabs are not saved) carries `panes` (`panes/saved.rs`): the tree with its ratios, numbered leaves
(0 the tab's own pane, `k` the shell started in `folders[k - 1]`) and the focused leaf; no commands,
names or screen contents. Reopening the tab puts the layout back and starts each shell again in its
saved folder, or the tab's own folder when that one is gone or does not answer within 300 ms
(asked on a thread of its own, so a network share that hangs cannot hold the window; a new split's
folder is checked the same way). A shell that cannot start loses only its pane: its leaf is taken
out of the tree and its sibling takes the space, the keyboard going to the tab's own pane if it was
that one. Either case is said in one notice per tab, naming the pane's folder and why. The folder
is where the shell was started; a later `cd` inside it is not known to the app. A row it cannot read
as a layout (shape, leaf numbers, ratios outside 0.02–0.98, relative folders) reopens the tab
unsplit; older builds ignore the field.

**Panes in Chat** (`view/chat/drawer_panes.rs`, designed 2026-11-28). The drawer of a split tab
has a switcher at the right of its header, "Claude · tiles · server": the tab's own pane first,
then the shells in reading order, each named after the folder it was started in, or "Shell n" where
two share a name (cut at 18 characters; numbered only, "1", "2", in a window too narrow for the
names; left out where even that does not fit). The shown one is in a filled pill. The drawer shows
one pane at a time (`Chat::drawer_pick`, read through `Chat::drawer_pane`), and keys, paste,
the mouse, the wheel and find in the drawer go to the pane it shows (`Tab::focused_pane` returns
it in Chat; a dropped file still goes to the message box). Only pane 0's input counts for Chat; its send gate, cards,
working line and screen readers read `Tab::term` whatever the drawer shows, and every write of
Chat's goes there. A shell is shown only while the drawer is open by the user's hand
(`Drawer::Manual`) and Claude Code asks for nothing (any reason but an ended program): whatever is
about Claude Code shows Claude's terminal first, a question, a permission, a menu, a failed card,
the shell manager, "Open terminal" or "Focus terminal", Press Enter and Stop, and the switcher's
shells are greyed and take no click while it asks. The drawer always opens on Claude's terminal,
and Chat's layout starts on it each time; a closed shell takes the drawer back to it. Going back
from a shell lets go of the keyboard (it goes to the message box): the next key was meant for the
shell, and on Claude Code's prompt a digit or Enter answers. Nor does the message box take it
when the shell had the keyboard: every key, text and paste is swallowed until the user clicks
(`Chat::shell_keys_held`, review F6 of 2026-12-01), and once one was the composer says that
Claude Code took the terminal back and to click to type there; the terminal does not take the
keyboard by itself meanwhile. A drag or a press reported to a program in a shell the drawer no
longer shows is ended on the next tick (`Tab::stop_hidden_shell_pointers`, F43): its release goes
to the pane shown. A key to a shell in the drawer also
counts as typing for a second (`keeps_keyboard`), so a drawer that opens for a permission does not
take the keyboard then. While the drawer has the keyboard the gate writes nothing, whichever pane
it shows, as before. A shell is never resized to the drawer: `Screen::resize` cuts lines and never
brings them back (toolkit item 23; no reflow at pin 4969c96), so the shell keeps its pane's size and
the drawer is a window on its grid (`shell_grid`; `term_area` is the whole grid behind it, so the
mouse and selection map as usual), clipped to the drawer. The window follows the cursor down and
across; Shift+wheel (or a sideways wheel) over it moves it sideways, up to the last column, and a key
to the shell follows the cursor again. A thin bar under it says where it is when the shell is wider.
Picking a pane tells the programs that asked of the focus change; going back for Claude Code does
not.

### Idle tabs and memory

Every Claude tab runs its own Claude Code (680-950 MB each on 2026-11-28, growing with the
session) with its MCP servers and shells beside it; one process cannot serve several tabs. The owner
found 4-5 tabs too much (2026-12-01), so idle tabs give their memory back (`tab_memory.rs`).

**Idle.** A Claude tab is idle while it is not the one shown (behind a minimized window the shown
tab counts as hidden) and its Claude Code is at rest by the facts a goal's reminder waits for
(`goal::unrest_for_memory`): no turn on the screen or in the transcript, nothing asking (a
question, permission prompt or menu), no send, queued message, goal reminder or `/rename` on its
way, no handover continuing in it, no subagent running, no background shell, MCP task, workflow or
background agent still to report, and the transcript read to its end (the automatic handover's
background scan). A new transcript record or a key sent to Claude Code from Chat or the terminal
starts the idle time again. The tabs are looked at every 30 seconds.

**Free the memory** (Settings › Claude tabs › Chat, "Free the memory of idle Claude tabs", on by default).
After 5 minutes idle Switch asks Windows to empty the working set of the tab's process and every
process under it (`SetProcessWorkingSetSizeEx` with both sizes -1, on a thread of its own). Nothing
is ended or limited: the pages go to the standby list and come back on first use, so the next turn
in that tab may start a little slower; commit is not lowered. Once per idle time. The process tree
is read from one ToolHelp snapshot; a "child" older than its parent (a parent id Windows has given
to a newer process) is left out. Measured on 2026-12-01: a Node process holding 600 MB went from a
650 MB working set to under 1 MB (`tab_memory::tests::measure_a_node_process_holding_600_mb`,
`--ignored`).

**Sleep** (Settings › Claude tabs › Chat, "Sleep idle Claude tabs": Never, the default, or after 15 min, 30
min, 1 h, 2 h or 4 h idle; `idleTabs.sleepMinutes`, a time from 1 minute to a day typed into the
file is kept). A tab idle that long ends its Claude Code as closing the tab ends it (the terminal's
program and what shares its console: MCP servers, shells) and stays in the strip as "… · asleep",
with its transcript view, goal, split panes and message box. It sleeps only when, besides being
idle, nothing that ending the process would lose or break is there (`sleep_hold`): Claude Code's
input line is visibly empty (text typed there lives only in that process; Chat's own draft stays in
the tab), its session is verified and the tab has its account and folder, no goal may still send
(an active goal, or the notice that a goal is over while it may still go alone), no handover is being written for the session,
and no monitor is running. Sleep also checks the loaded records since the process attached to this
session for tools that can start a later turn (`ScheduleWakeup` of a `/loop`, `CronCreate`, `Monitor` or
`RemoteTrigger`). The tab shown never sleeps, behind a minimized window too.

While it sleeps the tab holds its session as an open tab does: opening the session from the list
shows the tab ("Already open in a tab"), and deleting it is refused. Nothing is sent to it: Chat's
gate reads a tab without a program as ended, the automatic handover and the goals only watch tabs
that run. Closing it asks nothing (nothing runs in it). The saved tabs keep it as an open tab, so a
restart of Switch opens it running.

It wakes when it is shown, or when something of Switch's is to go to it (a goal resumed from the
tab's menu, a rename or a handover set for it): the session is resumed in the same tab by the
launch that reopens a session (`prepare_resume_mode`, the launch reservation, then
`relaunch_terminal_tab`, or `try_relaunch_stream_tab` for a JSON tab), with a new
pane as a reopened tab gets; the message box's draft and the Chat layout are carried over. The new
Claude Code is sent nothing before its prompt is idle, as for any reopened tab (a message sent
meanwhile waits in the gate). A wake that fails leaves the tab asleep with its pane and draft and is
tried again every 2 seconds while the tab is wanted; a refusal is reported once, and "already
running" only after 10 seconds (the ended process may still be on its way out; after that the
session was opened somewhere else). Changing the setting to Never does not wake sleeping tabs; they
wake when shown.

Review of 2026-12-01 (F11, F16, F23, F44, F45, F46): the memory look reads each hidden tab's
transcript itself (`refresh_for_memory`: collect what the last look asked for, ask again), because
the progress loop leaves a hidden tab without work alone and its stale model kept it "in a turn"
for good; a box holding a pasted or loading picture holds sleep (a draft carries only text and
files); a permission mode other than the one the process started in (`Chat::launch_mode`, the first
mode seen) holds sleep. Claude Code's own Ultracode lives in its process (a resumed session starts
without it, recorded with 2.1.333), so a wake does not carry it: the effort chip reads it again
from the new screen, off. A `/model`, `/effort` (also `/effort ultracode`)
or `/add-dir` given to the process (its records since it attached) holds sleep too (verification of
F23: a wake would silently go back to the default model or effort). Not kept over a sleep:
"allow for this session" answers (more prompts, never fewer), the undo history, the caret, the
panel choice and the scroll position. An explicit Chat to Terminal switch is an exception.
The tab holds the session ID, the top transcript item and the offset within it across engine
changes. A follower has no saved item. Returning to Chat follows the bottom immediately if
the session changed or the item is missing. A native tab's pane resolves the message ID against
its own local offsets. Both readers request up to ten earlier pages if needed,
one at a time. Explicit transcript navigation cancels restoration, including while a
history request is in flight.
A JSON tab sleeps by the same rules plus its own (`sleep_hold`: a background task of its process, a
Stop not yet answered): its stdin is closed and the process followed until it has gone, and the
permission mode it had is given to the wake (`Asleep::carry`). In a terminal tab,
sleeping asks Claude Code to leave first: `/exit` is typed at its idle prompt, Enter a second
later, and the program is dropped when it has gone or 8 seconds after the Enter (closing the tab's
own TerminateProcess ending only as the fallback), so its SessionEnd hook and its saves run. Both
keys go through the gate's write and checks, read just before each (verification V3-N1): `/exit`
only on Claude Code's idle, empty input of a hidden tab with nothing that holds sleep, and Enter
only once a later frame shows the input holding exactly `/exit` with the cursor after it, nothing
typed since, no turn, dialog, menu or list with keys. Anything else (the tab shown, a key typed, a
dialog, no exact echo within 3 seconds) and sleeping gives up: no Enter, the line emptied with
Ctrl+U only while it still reads exactly `/exit`, otherwise left as it is, and the tab stays awake
with its idle time starting again. A Ctrl+U the checks refuse at that moment is tried again at each
look (every second) while the line still reads exactly `/exit` and nothing was typed since. A tab still leaving is not woken until its program is dropped.
Each sleep leaves an `/exit` record in the transcript, which moves the session's modified time.
A wake that keeps failing is tried every 2 s for 10 s, then every 10 s, then every 30 s (each try
scans the running sessions). Once it has reached the 30 s step and failed again, the tab's notice
says so with "Try again" (backoff starts over) and "Close tab" (the normal close, which asks when a
split shell still runs); the message box is never touched. There is no "Start fresh" (V3-N2): it
only repeated "Try again" (the owner's meaning, resuming the same session as a normal reopen, is
what a wake is), and a new conversation in the tab would change its identity (session, goal,
handover and crash-safety record); a new conversation is a new tab.

A fork (`continued-in`) recorded while a tab is hidden is followed by the memory look that read it
(V3-N4), as the shown tab's own read follows it.

Not done: restarting a tab whose process grew past a size (TODO's idea 3), sharing MCP servers
between tabs (idea 4). Not seen in the running app (2026-12-01): both were built and tested
against the gate with recorded screens and a stand-in process, not with a real Claude Code tab.

**Not there:** links in the terminal,
font-family settings; Shift+Insert and the Insert key (the window host
has no name for Insert); input-method composition (the host turns input methods off on Windows).

## Session view

Terminal tabs for Claude sessions (including forks) can show a read-only transcript beside the terminal.
The tab-strip button, Ctrl+Shift+E and the command palette toggle it. The splitter holds the width of the
right pane. Both the explicit visibility choice and the splitter width are stored in `window.ini`;
without an explicit choice the pane opens from 1100 logical pixels up. Shell and sign-in tabs never
have a pane.

Resumed tabs use the transcript file already found by the session scan. New and forked tabs attach
only after the terminal PID, account and working directory identify one session ID. The pane says
when identity is unverified or ambiguous rather than selecting the newest file in a shared project.
For new and forked tabs the verified ID must name a fresh transcript in the launch folder's encoded
directory. For wrapped processes, the live CLI PID must belong to the terminal's process tree; otherwise the pane
stays unattached. Claude Code writes a new session's transcript only with its first prompt: while the
live record names this tab's process and a valid ID whose file does not exist yet, the pane pins
that ID and Chat may send one message (an ordinary Send needs the usual quiet, visibly empty prompt;
with no transcript no turn can be running). Later sends wait until that exact file appears; a record
naming another session first, or a file whose recorded folder differs, keeps the refusal. Such a tab is
not yet routed, marked seen or restored.

Session view has six pages over the incremental transcript reader: Conversation, Tasks, Agents,
Shells, Files and Outputs. Agents is the same list of cards as in Chat's panel.
In both views, a tab with active work shows an accent-filled badge with the running count and
the total, such as **3 / 12**. Each number above 99 reads **99+**. Tasks counts in-progress rows
only while the session has a verified running Claude Code process. After exit or in history
without a live process, those rows have a neutral mark and read **Last marked in progress**.
Agents counts running and waiting
agents, active MCP tasks and active Ultracode workflows, once per card. Shells counts running
background shells and monitors. The counts update with the rows, including changes reported by the terminal
agent list or the parent process. Chat wraps its tabs to fit the panel. Session view keeps its
proportional tab widths while the running badges fit their tabs. If a running badge would be
clipped, it sizes the tabs to their contents and wraps only if they need another line. After the last
item ends, the usual total returns. Files and Outputs always use their ordinary totals.
In Chat's panel the first tab with something in it shows until the user picks one, and a panel asked
for by the Shells chip below 900 px stays while another tab is shown. Chat shows the same five beside the conversation in its Details panel. Conversation
opens on the newest messages and follows appends until the user scrolls back; Jump to latest resumes
following. In Chat that is a round button at the foot of the conversation while it is scrolled back,
in a strip of its own: no text is drawn (or taken by the pointer) under it, and the rows below the
strip come into view as the conversation reaches its end, where it follows again and the strip goes.
**Unread since** (owner, 2026-12-17; `view/ui/unread.rs`). A chat tab (a Claude tab's Chat, the
native tab) that got new entries while another tab was shown draws a line, "Unread since 20:41",
above the first of them when the owner comes back: the time that entry was recorded, in the format of
the messages' own times (with the date when it is not today, said again at the zone's next midnight; the time the
tab was left if the entry has none). Entries are the answers and the other rows the conversation
shows (a run of calls, a notice), each counted once, by the row it first appeared as; never the user's
own messages (a message queued before leaving and taken while away is not unread), and never the
steps of a run, open or folded: a run on screen before that grew while away is not new, and a new run
has its own line. A tab that followed the end opens with the line near the top of the view, unless
the end shows it once the reader has read as far as the transcript went at the switch (a record
still being written included); scrolling before that cancels it. A tab
scrolled back keeps its place and the line is where it falls. The line stays until the tab is left,
and the next visit decides afresh.
Decided on the switch, not per frame: each frame compares the shown tab with the last one, and only a
change tells the two chats. Each layout of Chat's conversation notes where what it showed ends (for a
Claude tab, where its reader had read the transcript to; else just after its newest entry); leaving
keeps the last such note, so an entry that came after the last frame drawn is unread, and whether the
view followed the end. Coming back names the range from that note to where the conversation ends at
that moment: a native tab takes its updates while hidden, so its newest entry; a Claude tab's
transcript is read only now and then while hidden, so the file's length, and the first poll after the
switch brings the rest in. The first layout that holds a row of that range places the line above it,
once; later layouts keep it on that row. A switch with nothing new lays nothing out again, and one
with new entries reuses the shaped text. No line in the terminal, the Session view beside it, or a
subagent's conversation; none for a tab not shown since it opened (one restored at start or opened
in the background); none for what a view showed while its history was still loading, nor for history
loaded with Load earlier; none after a tab shown and left again between two frames. A conversation
read afresh drops it rather than guess: a new reader (a `/clear`, another session) for a Claude tab,
a reload that numbers the entries again in a native tab (also when a snapshot puts a missing part before a
message's others: their ids would name other parts, so the session sends the items afresh); and a line
whose row is gone (a rewind took it) goes, rather than move. A reconnect that loads the same history
keeps what was seen. Each window
keeps its own: a session open in a second window counts there as that window's tabs show it.
Chat also has **jump lines** (owner, 2026-12-02, as ChatGPT has them; `view/ui/jump_lines.rs`): in
the window's margin right of the conversation, a short mark for each message the user sent (not
Claude Code's own), placed by where it stands in the loaded conversation, at least 6 px apart or
spread evenly when more do not fit. The one in view (the last starting above two fifths of the view,
or at the end the last shown) is drawn in the accent; pointing lengthens a mark and its tooltip says
the message's first line; a click puts the message at the top of the view. While earlier pages are
not loaded, a dotted mark at the top stands for them: a click loads page after page until one holds a
message of the user's, then jumps to the newest of those. No marks while the conversation fits the
view, in an agent's conversation, or beside the docked Markdown panel. Both Chat and Session view support wheel scrolling, thumb drag, and track clicks that page
by a viewport. Conversation opens from a 256 KiB tail slice. Each **Load earlier** press reads
backward on the worker in slices of up to 256 KiB, until it adds 20 visible conversation items
(before folding tool groups), three earlier prompts, or reaches the start of the file. A press
reads at most 8 MiB, including boundary scans; at the cap, the button stays available and the next
press can continue, even inside a long record. The prepend keeps the scroll anchor. Agent
transcripts, reachable from expanded tool details and the Agents page, use the same paging rule.
A cursor checkpoint detects a replacement or truncate-and-regrow near the read position.
Transcript lines over 48 MiB are skipped, picture reads respect the same containing-line limit,
and sidecar metadata over 1 MiB is ignored.

**Agent cards.** Chat's panel and the Session view's Agents page list agents, MCP tasks and workflow
runs together: running and waiting first, then newest start, unknown start last within each group.
Equal starts keep agents before workflows before MCP tasks, in transcript model order. Agent cards show
title, type and model when known, depth, tool-call count, elapsed time, last tool and status.
Click an agent card to open its transcript.
An update elsewhere in the conversation does not cancel a press on an agent card. Releasing
over a different agent after the cards move, or after following a different session, opens nothing.

**Boxes in a native chat's Agents page** (owner, 2026-12-25; `view/opencode/panel/boxes.rs`). Subagents,
worker jobs and workflows open in place like a background MCP job's box in a Claude chat: an arrow on
the head, one frame around the head and the rows, and one group of buttons under them. The facts of both
come from `agent_card::facts`, which leaves out what is not known. The open head shows the whole title,
since the facts repeat the rest. Which boxes are open is kept by ID, so a new state or order does not
close one. Every button carries the ID and the start (for a job, the process) it was drawn for, and both
are looked up again on the click. Stop… is replaced by Cancel at the same place, with Stop agent or
Stop job after it, so a double click takes the question back. An opened box low in the list scrolls up, so its
buttons can come under the pointer: the second press of the double click that opened a box presses nothing
but its head. Rows and heights are made again only when the list, the shown conversation, an open box, or the
width with a box open changes: what a subagent does counts only while its box is open, and never makes the
conversation's rows again (`Child::drawn_alike`). Texts from a job's file are masked with the session's keys
when they arrive, not while drawing. **Show call** goes to the newest call with the ID that is not younger
than the subagent, since some providers use an ID again.

**Subagent states.** Every place agents show (Details › Background, the header of a subagent's
conversation, the Agents page) says one of running, waiting, finished or stopped (the word "Interrupted"
or "Failed" when that is how it stopped) in a word beside its mark (◉, ◐, ✓, ■), and `?` Unknown only
when nothing tells. Chat's card tooltip says where the state was read, and both panes explain
Unknown on the card. Claude Code 2.1.332 marks only an end: its sidecar (`agent-<id>.meta.json`)
gets `finished: true` when the agent ends (also when it is stopped, and also when it starts
waiting on its own background work) and `stoppedByUser` or
`sweptByStop` for a stop, never `finished: false`, and an agent stopped from its list or cut off by
a closed session may get no mark at all. The reader takes an agent's end from, first to last: a
`<task-notification>` whose `<task-id>` is the agent's id (`completed`, `failed`, `killed` or
`stopped`; a user record, a `task_notification` system record, or a `queued_command` attachment
when it came while a turn ran), the result of the Agent call that ran it in the foreground (not a
background launch, `status: "async_launched"`; an `is_error` result reading "[Request interrupted
by user for tool use]" is an interruption), the sidecar, and the newest record of the agent's own
transcript (an answer with `stop_reason` `end_turn` or `stop_sequence` and no tool call, or Claude
Code's "[Request interrupted by user]"). History paged in later can settle an agent. The terminal's
agent list under the input outranks the files (a row whose status starts with its running time is
running, "stopped …" stopped). A row counts only when it is the list's
only one with its type and description and the transcript knows exactly one such agent. The input
with no list under it clears what the list said; a screen that covers the input keeps it. A row
is compared with the agent as it was when the row took its state, not when the list was last
redrawn (other output redraws it), and by record times, not by the order the reader delivered
them (a reader that idled with Session view hidden catches up later): a Running row gives way
to an end recorded since (another kind, or the same kind after newer records of the agent's that
show no call or model request open: an old end the files still hold is no second end while the
agent works), and a stopped row to a record or model call that is new since the stop was seen and
dated after it; a row that changes state is new evidence again (an agent resumed). After a stop the input's hint row offers "↓ to resume subagent" over the
same list: its rows are read, never driven. A stop the list showed stands once its row is
cleared, until the agent records something dated after it (a record or a model call) or its end
is recorded: a stop may leave no mark, and a call it left unanswered must not make it Running
again. Those stops are kept per session for the tab's process, across a `/resume` away and back.
The list is read with Chat on and off (Session view shows the same agents), and parsed again
only when the terminal drew something or the agents changed, never for a session with no agents.
If neither the list nor a recorded end tells, an unfinished tool call in the agent's own transcript
shows it as Running as long as the verified session's tab process is alive and the call dates
from that process. Resuming a session doesn't restart a call left open by the previous process.
For a call without a timestamp the reader uses file creation, or the last poll before the record
was appended. A later write does not change a call's date. Calls are matched to results by tool
use id, so one result doesn't close other calls in the same batch. A model call with no answer
yet (an `api-request` record, which Claude Code writes as it sends each call, with no assistant
or user record after it) shows the agent as Running the same way: the model may think for
minutes without a write. For a session the process moved into with `/resume`, a model call
counts only from the last read of that tab's own live record that still named the session before
(the move came after that read, dated from when the read started; a scan of another tab's
records, or another process's record naming the same session, does not count as one; a `/resume` away and back keeps the first time), so a call another process left open
there does not read as live. Only model calls are cut there: the background work a `/resume`
carries into the session (monitors, MCP tasks) keeps the process's start. Otherwise a
write to the agent's transcript in the past two minutes suggests it is still running. A background
launch alone cannot tell whether an agent survived a closed session. Once the tab's process exits,
neither a pending call, a recent write, nor a stale Running row can keep the agent marked Running.
If its ending is missing, the card says Unknown and explains that Claude Code exited. These
fallbacks are for display; the goal and permission checks do not use them.

**Waiting** (owner, 2026-12-01). An agent that stops while its own shells, monitors or agents still
run leaves its own transcript ending in `end_turn` with no call, which alone reads Finished. Claude
Code says so in a `<task-notification>` for the agent's task id with the summary `Agent "X" is
waiting on its own background work` and a note beginning "This agent stopped with background work of
its own still running" (the same task id notifies again when it really ends). The reader keeps the
position of the newest such notice by task id (either text counts, in all three record shapes: a user
record, a `task_notification` system record, a `queued_command` attachment; a notice comes as a user
record and again as an attachment, so order is the position in the file, never the timestamp). The
agent is waiting while that notice is newer than any later notification (`completed` is Finished,
`failed` Failed, `killed` or `stopped` Stopped) or successful TaskStop of the id. A TaskStop
is recorded on its own, wherever it is read, and ends a wait only when it is newer than the notice
(source `Stop`), so paging history in later gives the same answer. A notice written after a stop
(one queued before it and delivered late, seen in two recorded agents) does not reopen the agent
unless a SendMessage to its id lies between the two, the only way a stopped agent resumes. The notice counts only while the
agent's own newest record is still its final answer: if its file shows it working again (a call, a
new write) it is Running by the usual evidence, and a notification older than the notice is ignored.
A SendMessage to the agent (by its id or the name it was launched with) after its newest
notification revives it the same way (owner, 2026-12-02: an agent that finished and was sent rounds
of fixes still read Finished): that notification no longer ends it, and once its own file has
taken the message up its sidecar's `finished` (never cleared) and its old final answer do not
either, so it is Running until its next notification. Before its file grows it still reads
Finished, from those (a message that never reached it changes nothing). A message by name reaches
the agent that holds the name then: the newest launched with it before the message, so an
earlier agent of the same name is neither revived nor un-stopped by it. The same holds for the
end another agent's file gives an agent it launched (an agent's agent): a SendMessage in that
file to the agent, by its id or the name that file launched it with, after the notice, takes the
end back (`Sidechain::sent`), so the agent's own file decides again whether it runs or waits.
A wait takes the
place of the result, sidecar and own-transcript ends and shows no end (`Subagent::waiting`). Without
a notice, the agent's own `agent-<id>.jsonl` is read with the session's launch rules (a shell's
`backgroundTaskId`, "Monitor started (task X, ...)", `async_launched` agents and workflows; a
`<task-notification>` or TaskStop in that file closes one): launches still open after its final
answer also mean Waiting, unless a notification, result or sidecar ended it. This applies only to
agents with no sidecar end, and a sidecar end suppresses it on purpose: 2.1.332 writes
`finished: true` when an agent starts waiting too (208 of 232 recorded waiting agents), and the
agent's own file does not record the end of work that finished after it stopped, so it would hold
launches open for good. The card says Waiting
with a half-filled mark, is sorted, counted and timed with the running (display only: `Status::active`), is not "ended" so a
message can be sent to it as to a running one (the terminal's list must still show it; the card shows Waiting over the list's Running, but the
gates still read the list's Running through `Status::recorded`), and the terminal's own Stopped
word still wins. When the tab's Claude Code process has exited, or was resumed in a new process
after the agent's last record, it is Unknown, "Claude Code exited while it waited on its own
background work", for nothing will report. With no tab at all (a session opened from history,
or run outside Switch) and no list, a waiting agent shows Waiting only while its own transcript was
written in the past two minutes; otherwise it is Unknown ("It was waiting ... when last recorded"),
as every other active state needs fresh evidence. An agent whose own file ends on a hand-back result with
`toolEndsTurn` (no text after it) counts as stopped for the notice, as one with a final answer does;
a Monitor's expiry event (no status) closes it. The goal, handover and send gates are unchanged:
`Status::running` is Running only. Two readings keep main's result: the goal's launch gate reads
`Subagent::held_end` (the end a wait took the place of), so a wait without one holds the goal as
Unknown did; and the permission-prompt check (`subagent_may_prompt`) counts a waiting agent as not
ended, so a call whose agent waits is not assumed alone (a waiting agent may resume and ask).

Chat and Session view use the same conversation projection, painting and input. Prompts sit in
right-aligned tinted bubbles; cardless answers use a palette-accent Claude mark and body-size prose
(16 logical px in Chat, 14 in Session view). Tool rows recede behind the answers: indented, low
one-line notes without a box, in the palette's muted text (the name included, no accent) with the
status and duration fainter, a chevron in front and the duration right after the target. They sit
close together and close under the answer that announced them. A failed call keeps its status in
the warning colour on a soft wash of the warning ground; a running call keeps its pulsing accent
status. Hovering fills the line with the hover colour; an opened row or group sits on the field or
pane colour. Each row shows the recorded status, the tool and its target, and the time between use
and result timestamps when both are valid and ordered. Runs of four or more consecutive tools start
collapsed into one quiet "N tool calls" line. Expand a row for the bounded details and any output
pictures; a group can be expanded independently of its rows.

**The user's own messages, rendered** (owner, 2026-12-02: a pasted `[title](url)` showed raw;
2026-12-13: pasted headings, lists, bold and tables showed as source). In Chat, `Preview::sent`
renders a message with the answers' renderer, every block kind included: headings, lists and
task boxes, quotes and notes (`> [!NOTE]`), rules, tables, emphasis, strikethrough, links and
code. The message box stays plain text. A `[label](url)` must have visible label
text, no title and a destination accepted by `links::url`, the same check used to open it. The
link shows its label in the accent colour; hovering shows the destination (`Ui::sent_link_at`,
`Target::SentLink`). A bare web address can be linked too. Inline code and fenced code blocks
use the answers' renderer on the bubble's colour. A fence may have at most one info word, such
as `rust`; the bubble reserves a header above the code for its language and Copy button. Paragraphs
keep their typed line ends (only at parsed prose soft breaks, never inside code blocks, multiline
inline code spans or quotes) and fit their widest line, with 4 px for a code span's background
(32 px more when a quote's or a table's box would otherwise wrap its text). A fenced block uses
the available width. A fence inside a quote or a list item is read as the parser reads it, behind
the `>` or the item's indent, and renders as code too. After parsing, single-word `__name__`
emphasis runs whose original source between delimiters is a plain identifier (`__init__`,
`__init_subclass__`, `__bold__`, `___x___`) are turned back into literal text from the parsed
spans' source positions without forcing the rest of the message to plain text (so code, links and
URLs are untouched by construction), while `**bold**`, `_a_`, `__*x*__` and `__two words__` stay
emphasis. The bubble ends at the last line, code box,
table, quote or rule, without the gap below it, and starts at a first heading's text, without the
room above a heading.

**When the whole message stays as typed.** Rendering must lose nothing but Markdown's marks.
A picture, footnote, HTML (a tag, `<details>`), math, an indented code block, a table over 500
rows, 4,000 cells (rows × widest row) or 200 columns (the pinned renderer stops at column 200 and
scans cells quadratically per row separator during synchronous layout) or a link to
anything but the web leaves the whole message as typed. A second check
(`preview::faithful`) compares the shown characters with the source in order, allowing for link
and code delimiters, accepted destinations, fence lines, whitespace and the marks of
`preview::line_marks`: a quote's `>`, a list's bullet or number, a task box, a heading's `#`s, a
line that (after quote and list prefixes) is only a rule, an underline or a table's delimiter row,
a table row's pipes, and runs
of `*`, `_` and `~` at a word's edge. A run beside a `/` or `\` or between two letters or digits
is not a mark, so `src/**/foo` or `2*3*4`
taken as emphasis keeps the whole message plain (in code they are kept anyway).
Table rows are looked up, not rescanned, so a long table is checked in time linear in its length.
An escape that takes a backslash, a decoded `&amp;` or a dropped link definition also keeps the
whole message plain. Messages over 64 KiB, messages without Markdown, and prompts in the Session view stay as
typed. Only the look changes: the message's text is what was sent (`Body::raw`), so Copy, Copy message, Branch,
Rewind, recall, the queue's matching, the send's echo checks and a goal's reminders all see the
sent text; a selection copies what is shown, which the check keeps equal to what was typed but for
the marks. Left: a non-Markdown file path in a rendered message (a `.png`, a `.pdf`) is not a link
as it is in a plain bubble; the answers' renderer links only Markdown files and web addresses.

**Selecting and copying.** A selection runs from an anchor to a focus, each a row (by its stable
identity, so it survives an appended message) and a byte in that row's shown text, so a drag or
Shift+click can cross messages; dragging past the top or bottom scrolls. A double click takes a
word, a triple click the message; a drag after either goes on by whole words or whole rows, from
the first one in either direction (the message box's drag after a double click goes by words too). Ctrl+C copies the selection, the rows' parts joined by a blank
line (in Chat, where keys go to the message box, when the box has no selection of its own); Ctrl+A selects the whole loaded conversation. The right-click menu has Copy and Select all,
and over a message Copy message (its Markdown source). Selection Copy stays plain text. **Quote
reply** (`view/quote.rs`) adds the selected text, as Copy gives it, to the end of the message box as
a Markdown quote with the caret on a line below it, as one undo step; it is greyed where the box
cannot take it (a card in its place, a locked draft, a shell line). Each
top-level code block of an answer has a **Copy** button for its code alone.
In Chat a small, muted time sits under each prompt and answer with a valid transcript timestamp. It uses
the local clock: hour and minute today, with the date on other days. Where there are buttons, the
time comes first. Buttons sit under your messages and each turn's last answer. The time and the
buttons show together (owner, 2026-12-02: a time that never went away was noise): while the
pointer is over the message or its footer, and always under the newest answer, even while the
next prompt is waiting for an answer. In a narrow column the buttons can show just their icons.
Their room is kept even when hidden, and the conversation scrolls through the full footer of its
last message. A press on one conversation cannot activate a button in its replacement.
**Copy** copies the message's Markdown source (as Copy message does).
**Rewind** is "Rewind to here…" of the menu, through the same
start and checks, under a prompt the CLI's rewind list shows. **Branch** starts a new session,
as the tab's account, that continues from a copy of the conversation cut at the end of that
message's turn, so that the copy ends where Claude Code can go on (`view::model::branch_cut`): a
turn ends right before the next prompt typed at an idle input (a message sent while it ran goes
on in it), the newest one at the record of its end (`end_turn`, no call pending). It is offered
under your prompts and under a turn's last answer once that turn has ended; never mid-turn, right
before a message sent during the turn, or in a subagent's transcript (whose items are not the
session's). Claude Code 2.1.332 cannot resume a session up to a message interactively (its hidden
`--resume-session-at` is for print mode), so `core::branch` writes the copy, off the window's
thread: the transcript Chat reads (its own file, which must be the one the Sessions list names
for the session, compared as resolved paths: a further account reads it through its `projects`
junction) up to the cut, under a temporary name and then linked to `<new id>.jsonl` beside the
original, or on a volume without hard links the finished temporary copy moved to that name (a
move that fails when the name exists), so the transcript's name appears whole or not at all and a
crash midway leaves only the temporary copy; neither ever replaces a file, a temporary name
someone else holds is left alone, and temporary copies older than ten
minutes that a failed branch left are swept; each record's own `sessionId` is set to the new id, in
place where it has the usual `"sessionId":"<id>"` form, else by reading the record. A cut that is
not at a line's start is refused. Then `claude --resume <new id>` (`launch::branch`). The original
is not touched; the branch is marked as a copy of it, as Open a copy's is. File backups
(`file-history/<id>`) are not copied, so the branch cannot rewind code changes made before its
cut. Checked by `recorder compat` (script `branch`): cut copies resumed in print mode and in the
terminal show the turns before the cut only. The toolkit's
`richtext` manages no selection, so this is the app's (`view/ui/select.rs`) over the renderer's
selection rectangles and block boxes.
A compaction's summary is one closed line with its first sentence, past the headings and the opening
words that every summary has, and the time. Find searches the text it shows when open, read from its
Markdown without a layout, opens it while the current match is in it and closes it when that moves on;
one the reader opened stays open, as does one where the bar is closed. Copy message copies all of it.
A click that opens or closes a line leaves it in place, also while the chat follows the end; following
returns when the reader is at the end again.
Notices are rows like a tool row (their kind and the first line) that expand to the whole text,
at most 8 KiB, or 64 KiB for a finished agent's report. Claude Code's docs call the transcript
format internal; the shapes below were confirmed read-only against real transcripts (tests use
synthetic records). Anything else stays hidden rather than shown wrongly:

| Shown as | Record |
| --- | --- |
| Thought | an assistant `thinking` block `{thinking, signature}` with text; about half have none (omitted thinking) and are not shown; thoughts sit inside a tool group without counting as calls. With `"thinkingDisplay":"updates"` on the record, the terminal shows the block's text as an answer line ("· …"), so Chat shows it as answer text |
| Prompt | Claude Code wraps long pastes in newline-delimited `<pasted_content id="N">` tags with matching IDs (2.1.332 and 2.1.346); the transcript reader removes the wrappers (preserving literal or nested tags and keeping the original prompt text for display, Copy and search) and records each paste's byte range (`pastes`) so Switch can align its own record of sent paste cards with the transcript ("Long pastes as cards"); also an `attachment` `queued_command` with `commandMode: "prompt"` and `origin.kind: "human"`: a message typed while a turn ran, which Claude Code records only there (its `prompt` a string, or text and image blocks). It starts no turn and splits no turn's changed files; Claude Code's rewind list shows it where the transcript has it, so Rewind offers it as any prompt (recorded from 2.1.332 by `recorder compat`, script `queued`) |
| Message from another session | 2.1.332: a `user` record with `isMeta: true`, `turnOrigin: "peer"` and `origin.kind: "peer"` starts the turn; during a turn the delivery is a `queued_command` attachment with `commandMode: "prompt"` and the same `origin` inside the attachment. Read `origin.name` and `origin.body`, falling back to the `from-name` attribute and text inside `<cross-session-message …>` in `message.content` or `attachment.prompt`. Both body sources drop the trailing advisory starting at the blank line before `<artifact-content-authored-by-others/>` |
| Message from an agent | 2.1.330: a `user` record with `isMeta: true`, `turnOrigin: "peer"`, `origin.kind: "peer"`, and `origin.senderTaskId`, with an `<agent-message>` envelope in `message.content`. Show the nonempty `origin.body` and use `origin.name` if recorded. Ordinary mid-turn agent messages in attachments stay hidden |
| Monitor event | 2.1.332: a task notification (next row) with `<summary>Monitor event: "…"</summary>` naming the monitor and an `<event>` holding its text |
| Task notification | 2.1.332: a `user` record with `origin.kind: "task-notification"` and `turnOrigin: "task_notification"` for a turn started by a task, or a `queued_command` attachment with `commandMode: "task-notification"` (with or without `attachment.origin`) for a delivery during a turn. The `<task-notification>` in `message.content` or `attachment.prompt` supplies the summary and any event, result or note. Stand-alone older user records with the same payload also work without `origin`. `queueTranscriptOnly` task reports and `system` `task_notification` records still update background status without adding a row |
| Task notification (finished agent's report) | 2.1.330 and 2.1.332: a peer delivery with `origin.senderTaskId` and an `origin.body` starting with `[Subagent hand-back]`. An idle agent report is a `user` record, and a mid-turn report is a `queued_command` attachment with `commandMode: "prompt"`. The first nonempty line after the preamble is the folded preview. An expanded report over 64 KiB is cut with a visible note pointing to the agent's transcript. A companion `<task-notification>` that only points to the `SubagentHandback` report still updates agent status, but adds no second row whether it is `queueTranscriptOnly` or delivered during a turn |
| Answer to an incoming delivery | ordinary `assistant` records with `message.content` text blocks, including text before tool calls (`stop_reason: "tool_use"`) and the reply ending the turn (`"end_turn"`); their `parentUuid` links through the delivery or intervening conversation records. The reader shows complete records as they reach the file; the terminal can show text before the transcript has it |
| Hook error | `system` `stop_hook_summary` with `hookErrors` (strings); an `attachment` `hook_non_blocking_error` (`hookName`, `stderr`) except for Stop hooks, whose summary already lists it |
| Hook | an `attachment` `hook_system_message` (`hookName`, `content`), the hook's `systemMessage` |
| Stop hook feedback | Claude Code's own user record starting "Stop hook feedback:" (a blocking hook sent Claude back to work) |
| Stopped by a Stop hook | `system` `stop_hook_summary` with `preventedContinuation: true`: the hook's `continue: false` stopped Claude, with its `stopReason` (else Claude Code's "Stop hook prevented continuation"); checked against Claude Code 2.1.332's own code, which writes the summary with the hook's stop and then ends the turn |
| Memory | an `attachment` `nested_memory`: "Loaded" and its `displayPath` |
| Recap | `system` `away_summary` with `content` |
| Notice | `system` `informational` at `level: "warning"` (such as the Stop-hook block cap) |
| Interrupted | Claude Code's own user text for an Esc, `[Request interrupted by user]` or `… for tool use]` (2.1.332): not the user's prompt, so no bubble, no new turn (it does not move the newest prompt), nothing for Rewind, recall or a Branch cut |
| Prompt blocked by a hook | not seen yet; a text with "Original prompt:", as the docs quote |

Not shown: informational records below warning (usage-limit and goal notices), `turn_duration`,
`compact_boundary` (the compact summary keeps its card), `local_command` (item 47), `api_error`
retries, `permission_retry`, `bridge_status`, and the other attachments: context sent to Claude
(`hook_additional_context`, `instructions`, `prompt_snapshot`, `deferred_tools_*`, reminders),
`hook_success`, and `file` / `compact_file_reference` (files read into the context, most of them
again after a compaction; an @-mentioned file is already in the prompt's text). "Saved N memories"
lines are not records of their own and are not shown. Attachment records are parsed only for the
selected kinds above. Compaction and API errors keep their cards.

Handover freshness uses the record kinds in `crates/core/src/records.rs`. A rewind marker or an
attachment carrying conversation content after the covered end makes the summary stale and keeps
the original session from being recycled. Routine attachment metadata leaves the summary current.
An unrecognized attachment type also keeps the original, and the compatibility check reports its
type as `attachment/<type>`.

Cleanup after a handover requires an answer to the first prompt saved with the handover link.
Switch stores a digest of that prompt, so a local `/clear` or a later unrelated prompt cannot
authorize cleanup. Older links without the digest keep their originals. For `/switch-compact`,
only the recognized launch, its result, cleanup of its focus file and a closing answer repeating
the launch result can extend past the summary. Calls still open at the boundary must be resolved.
Account-copy cleanup requires both transcripts to match their verified versions, and identical
unknown attachments cannot prove a copy.

Incoming deliveries use the quiet, expandable notice row, not a prompt bubble. They do not
become the newest human prompt, confirm a send, appear in recall or Rewind, or split a Branch cut
or a set of changed files. An idle delivery that starts a turn can reveal a rewind only if it
produces a visible row and the older typed sibling at the same parent has a linked child. If
the typed prompt has no child, it may have raced the delivery, so it stays visible. A delivery
cannot itself be replaced as a prompt. Queued deliveries and hidden records never replace one.

The embedded Markdown viewer renders assistant answers and named Markdown files. Conversation row
heights are cached and only visible slices are rasterized. Bare or inline-code Markdown paths and
explicit Markdown link destinations are actionable when the reader worker finds a regular file.
Relative and absolute file paths stay inside the session’s working folder, except for exact paths
named by a successful Write/Edit in the currently loaded transcript. A bare file name (no folder)
that is also the name of such a written file outside the folder means the newest of those writes;
the session folder's file of that name, when there is one, is offered beside it in the viewer
("Also in <folder>"). This grants nothing new: only already written paths are candidates. Parent hops (`..`), device
and network paths, redirects (including junctions), and nonexistent files are not actionable. On
Windows only, a whole absolute path to an existing file outside those is a link that only shows
the file selected in its folder (Explorer's `/select,"<path>"`, the path quoted whole so a comma in
its name holds): it is never read or opened, from the conversation or the Outputs list
(`NamedFile::reveal_only`). Linux and macOS have no such helper, so there it is no link (release
review, 2026-12-09). Bash command text
and output do not infer file links. Successful Write/Edit paths to existing Markdown files get one
button per file at the end of the loaded turn. Click a path or button to preview up to 1 MiB of
UTF-8 Markdown on the right in wide Chat or in place of the reading body when narrow. A divider
between the conversation and the docked viewer drags its width (at least 300 px, the conversation
at least 320 px); the viewer's toolbar cycles a reading width (Narrow 560, Medium 720, Wide 900
px or Full, a centred column, after mdview's page widths). Both are one setting for the window,
shared by every tab and kept in `window.ini` (`markdown_split`, `markdown_reading`). The viewer
shows the file name and, under it, its full path. The preview
does not follow links in the document; images and optional math/diagram engine jobs are disabled
in both renderer surfaces. **Open in editor** rechecks the named file and asks the OS to open it
with its default association. Ctrl+click on an inline file link instead reveals it. HTTP(S) links
in answers still open in the browser; transcript attachments still use the picture pipeline.
Chat's conversation has its own Narrow, Medium, Wide or Full reading width in Settings → General,
stored per window in `window.ini` (`chat_reading`); it uses the same column sizes as the viewer.
The lines above and below the conversation (a read error, Load earlier, the working or waiting line
with Stop and Jump to latest, the terminal-answer hint) share the column's left edge and width.
The composer stays centred and capped independently. Conversation and Markdown scrollbars appear
on scrolling or hover, hold briefly, then fade; with reduced motion they disappear without a fade.
Their tracks remain interactive even when hidden.
Named UTF-8 code files in the viewer use extension-based syntax highlighting, with token colours
adjusted for contrast against the current page palette. Line numbers mark source lines; wrapped
continuations prefer whitespace or operator boundaries and hang under the original indentation.
An overlong token must split at a UTF-8 character boundary. Highlighting is cached, and unknown
languages and files over 256 KiB remain plain; file previews still stop at the existing 1 MiB limit.
Rendered Markdown retains the renderer's existing fenced-code syntax highlighting.

Only the visible pane requests polling: on terminal output, with a 500 ms fallback. Reader and
picture work run off the window thread; worker results wake the window rather than making it redraw
every poll. The tick that polls it and runs Chat's gate (`session_tick`) runs after each input
event, message and wake that leads to a frame, never inside a draw: a redraw asked for from a draw
starts the next frame at once, and animation frames (a caret, a spinner) need no tick. A typed key
and terminal output are the exception (owner, 2026-12-02: "text input must be smooth, always"):
a key does only its input work and draws (the composer's text field alone for a key that typed,
deleted or moved the caret or selection there, the terminal's region for bytes sent to the
terminal, whose echo then draws the rows it changed), and its tick,
the attention and usage checks and a held handover run at a wake right after that frame
(`typing.rs`); terminal output draws its rows first and ticks the same way. The field-only frame
(`KeyFrame::Field`, `draw_chat_field`) paints the field's rectangle on the box's ground with its
text, caret, selection and placeholder, and touches nothing else (the window's other hits stay);
it draws only when the window is as the last whole frame left it but for that text: nothing over
it (dialog, menu, palette, popup, tooltip, toast, picture or Session overlay), no other damage in
the same frame, the field where it was, the draft on as many rows as the box was laid out for, no
command or file list, and the same notice, Send look (something to send or not), shell mode,
attachments, lock and next-prompt chip as that frame drew (`composer::FieldBasis`). Otherwise the
whole window is drawn (a frame that had asked for the field alone asks for a whole one at once).
A test draws a field-only frame over a whole one and compares it pixel for pixel with a fresh
whole frame, in both themes. While keys keep coming
(400 ms after the last), those ticks run at most every 100 ms, so an Enter that sends waits at
most that long for the gate. `CLAUDE_SWITCH_KEYTRACE=<file>` writes each key's time from arrival
to its frame (and a terminal key's to the frame of its echo) with what ran meanwhile, and
`tools/keybench.ps1` types into a window by posting key messages to it, also with every core
busy (measured numbers: docs/TODO.md, "Completed follow-ups"). The gate's
own timing is its wakes (250 ms while a send or a queue waits, the quiet time, the stage
deadlines); a goal is looked at once a second, and on every tick only while a reminder or a
cleared goal's notice is on its way (owner's approval of the CPU review, 2026-12-01). Output that
changes no row of the screen (Claude Code's spinner in the title) is not hashed for Chat's quiet
time nor scanned for a permission prompt, and a title change alone does not rebuild the session
list. The app's settings (`showUsage`, asked on every event) and an account's `settings.json` (for
the context limit a goal checks) are read again only when the file's write time or length changes,
or two seconds after the last read; a subagent's `.meta.json` only when it changed. Image bytes are decoded with `mdshared-text`'s existing PNG/JPEG decoder and cached for
inline previews and an enlarged overlay. Pictures (pasted ones, those in an expanded tool row, and
tool-result pictures under the answer, where they were a "Picture" chip before) are thumbnails in a
fixed 240 × 180 slot so a late decode never moves the conversation; the picture keeps its aspect,
is never enlarged past its own pixels, and is captioned (the file it read, or the tool and its
number). A picture that cannot be shown keeps the slot and says why: too large, no longer in the
transcript, not a supported format, or not decodable. A click opens the enlarged overlay.
Opening a picture in the system viewer explicitly exports
a copy to the application's temp folder. No transcript is edited. The demo supplies a synthetic
session, writes only to temp, and appends a few updates without starting Claude Code.

## Handover

### Progress in Chat

The [handover card](screenshots/handover-progress.png) sits after the old transcript and moves
to the start of the fresh transcript when Switch follows it. The current step uses the palette's
spinner. A visible live card asks for one redraw per second. Checks record milestones and show
the elapsed time when Switch witnessed the start. Queued handovers and a first message waiting
for the user's Enter have a stationary indicator.

* Both destinations show **Waiting for background work** while Switch scans the transcript.
  A new-process handover also shows it while jobs are open or their status is unknown.
  If the agent has supplied a note, the card checks it off and keeps the same wait across job
  reports. Switch checks off the background step when the scan reports clear and the handover
  starts. An in-place handover can start with jobs still running. A note timeout can proceed
  without a note.
* The summary step covers reading the transcript and running the compact model. The manual
  workflow shows the writing job until review. An automatic summary advances when Switch
  takes a usable result. The save step includes waiting for the gate that lets Switch save it.
  A reviewed file already on disk has a check without a duration.
* In terminal and JSON tabs, the fresh-session check requires the handover to follow its
  destination after `/clear`. The first-message step ends on the terminal gate's own successful
  Enter or the JSON transport's successful send. Permission to read a long note establishes
  neither a successful read nor an answer, so neither is a milestone. Short notes travel inline.
* A stopped handover keeps the failing step and the same reason as its notice. Its card offers
  **Open handover** (the kept file), **Show terminal**, and **Try again** (the same kept handover in
  the same tab, with every check of a new start) only when no `/clear` ran or may have. Dismissing
  the card leaves the existing draft recovery and retry behaviour available. A running in-place card
  has **Cancel** until its `/clear` is typed.
* A `/clear` that does not show on the CLI input within the gate's wait (a busy screen) has no
  Enter written. Once the gate is done with that line (taken back exactly, or never seen), the
  handover waits 3 seconds and types it again from its first step, with every check, only if the
  input is then quiet and empty; 3 tries in all. Text appearing on the input meanwhile (a late echo
  of the first `/clear`) stops the handover without typing anything more. Terminal input while it
  is taken back stops it as before (the user's own Enter could have run it). Try again is not
  offered for an automatic handover nor for one whose summary no longer covers the session, and
  Cancel asks nothing again.
* The divider belongs to the destination's first page of messages. Its completion mark in
  `marks.json` records the source ID and, for an automatic handover, its sampled percentage.
  The early continuation link alone is insufficient after a crash. Older links without
  completion evidence produce no divider. **Open** selects the source in Sessions and shows its
  read-only conversation while it is still indexed.
  A confirmed in-place rename adds the name between the percentage and the source in both tab engines,
  for example **Handed over at 46% · renamed Class-Compass · from session 211e2301 · Open**.
  The completion mark keeps the name at handover. A terminal confirmation includes the command
  and output positions and the output record's UUID. A JSON confirmation includes the request ID.
  Later tab names do not change this history.
* With **A new tab**, the source shows preparation. The destination gets its divider when
  the session scan finds the reserved ID at the expected transcript path. Until the pin is
  finished the percent waits as `launchPercent` on the new session; the Switch that finishes the
  pin moves it into the completion mark and removes it. An older Switch that finishes the pin
  does not know the key and leaves it in the mark: harmless, as nothing reads it once the
  completion mark exists, and the divider then shows no percent.

**Hand over** reads a full sequential snapshot through the existing JSONL decoder with no
subagent files. A local reducer collects prompts and timestamps, the latest known task list,
Write/Edit paths, the last 15 shell calls, and six recent turns. A prompt is capped at 4,000 Unicode
characters with a marker. User image blocks become `[picture]`.

Who writes the summary (`core::helpers::Writer`): **Claude (Haiku, on the session's account)** by
default, through `naming::ask_claude_observed`'s isolation, with no question asked. An OpenCode
model or an endpoint of the native agent is a choice of the user's and needs consent for that
provider or endpoint. An automatic handover whose OpenCode writer fails goes on with Claude and
says so (`helpers::handover_order`).

To a writer outside (`Handover::make_consented`) only assistant text and fixed tool
category names are sent; the optional focus is data for emphasis only.
Tool arguments, paths, commands and the text of failed tool calls are not. A writer without that
limit also gets the failed calls' text (at most 800 characters each, the first line and the last
eight). The assistant's own prose
and the focus may still contain sensitive text; review the provider choice accordingly.
Raw prompts, transcription metadata, and the full task list are assembled locally. System/meta
records, embedded reminders, sidechains, tool results, image bytes, and thinking are not sent.

Every serialized request, including a merge, is capped at 60,000 characters. The worker emits
parts one at a time, prefers turn boundaries and splits oversized turns. Adjacent summaries
merge in bounded stages. Model replies supply only eight Markdown
fields (goal, where it stands, in flight and promised, decisions, standing instructions, errors and
fixes, open items, not verified); the application renders the headings and all local evidence independently.
Switch skips leading reasoning blocks and reads complete JSON objects with a summary key,
including inside a code fence, surrounding prose, or one enclosing object. The object with the
most of the eight keys is the answer, the later one on a tie: an illustrative object before the
answer loses to it, and an object quoted after it with fewer keys (a config's `{"instructions":
…}`, say) never replaces it. Missing, invalid and
placeholder values such as `Unknown.` and `n/a` become `unknown`. A readable part or merge can be
all unknown. An empty reply or one without a readable summary object gets one retry; if it still
has none, or the call fails, Switch names that part or merge. A final summary with no usable
fields also fails, and so does one whose fields say only that there is nothing (`None`,
`Nothing yet.`, `No open items.`, `(none)`, a dash, a list of those). A line counts as saying
nothing when it is at most eight words, has a denying word (no, none, nothing, not, n/a, …) and
otherwise only words that go with one (open, items, yet, at this time, so far, currently, …);
one word of substance keeps the field, so a real summary is not refused. A field answered as a list of strings is read as a Markdown list rather than
dropped. Neither failure renders an answer, previews or saves a handover, opens a chat,
or sends `/clear`. The finished handover has line breaks as LF and no other control characters
(verbatim prompts and commands can carry them): the first message's own check and the Chat
gate's paste refuse those, and a refusal after `/clear` would leave the session cleared. A final summary with just one usable field gets a coverage notice (no specific
field is required). The fixed prompt asks for at most 700 characters
a field (eight fields at 700 keep a merge of two summaries within one request); a longer one is cut at the last line break before 1,500 characters and ends with a
visible `[cut]`. That marker does not make an otherwise empty field usable. The prompt tells the
summarizer what it sees (assistant text, tool categories and the text of failed calls),
that the user's prompts are appended verbatim afterwards, and never to infer that a permission
was given or a rule lifted; it defines "instructions" as the user's rules still in force (no
tasks or next steps), and "in flight" as jobs, workers and reviews still running or unread with
id, worktree, branch and state and what was promised for when one reports. When partial
summaries disagree the later wins, unless it says unknown, and items a later part shows done are dropped. The Files
section leaves out paths in temporary and scratch folders and keeps the 30 most recently edited
(saying how many older ones were left out); the task list is marked possibly stale.

When the user gives no focus of their own, one is picked locally, without a model, from the
session's tool calls: **coordination** when at least three calls hand work to agents or workers
(Claude Code's Agent or Task, SendMessage, Workflow, MCP tools named for workers or agents), they
are most of the calls that act (edits, shell and other tools; reads and searches do not count),
and own edits are at most a third of them; **non-code work** when the session acted but edited no
code file outside temporary folders and ran no build tool (cargo, npm, dotnet and the like); else
the **default**. The dialog's focus box is filled with that kind's text and its label says which
kind was picked; editing it, a `/compact` focus in the transcript, or `--focus-file` with text
makes it the user's own, which replaces the picked one. An empty focus file (the plugin with no
focus) counts as none. A transcript over 2 GiB (it is read as a stream; only prompts and answers are kept), or a record over 48 MiB,
fails the handover rather than silently dropping a possible user turn.

With an OpenCode writer: native OpenCode V2 is discovered on `PATH`. `opencode models` is cached in
memory, with manual refresh. Each request uses an empty temp working folder, disables project and Claude Code config
discovery, and defines a text-only agent in a process-local OpenCode configuration override. The app uses
`opencode run --standalone --archived --agent cs-handover-text-only --model <provider/model>
--title "Claude Switch handover" --format json --log-level none`, with UTF-8 input on stdin. The agent
has a one-step budget and denies tools; additional policies deny tools, MCP, skills, plugins and web
search. The CLI has no no-persistence flag; the run is archived, not deleted. OpenCode's installed
configuration and provider retention policies still apply. The worker kills and reaps its active
process on Cancel or after 120 seconds per request. Provider consent and the selected model are in
`config.json`. A CLI invocation with an OpenCode writer and without prior consent for its provider
refuses before reading the transcript. Both routes recheck persisted consent before sending each part or merge.

The preview is editable, with characters and approximate tokens (characters / 4). Its text wraps at word
boundaries (a word is cut only when it alone is longer than a row); End, Up/Down and a click past a
row's end stay on that row. The editable name and the full-width summary come before the
destination. Pick **Claude** (CLI or Desktop, and its account), **Native** (and its model), or
**Codex**. For Native the note is the new tab's first message; for Desktop it is copied for you
to paste. **Continue** opens the selected destination; **Continue here** uses the current Claude
tab when eligible. Copy, Save as… and ChatGPT are separate actions, behind **More** or
**Copy, save or share** where space is limited. Back and Cancel stay in the footer. The edited
summary is saved before continuing so a failed opening can be retried.
Local Markdown files live in `handover/<session-id>-<time>.md` beside config; the newest 20
are kept per session. An opened edited handover is kept as a new revision. Save As never
overwrites an existing file. Native Claude Code receives `claude --session-id <new-uuid> --name=<title> -- <text>`
in the original folder with the selected account's normal sanitized launch environment. The
interactive CLI documents no stdin/file argument for a first prompt, so short text is one native
argument (no shell); above 15,000 UTF-16 units a short prompt asks it to read the saved file, and
the session may read exactly that file (`--allowedTools=Read(//c/…/<file>.md)`, the form Claude
Code writes such paths in): the handover folder lies outside the project folder, where Claude Code
2.1.332 asks before a read in manual mode. A path the rule could not name exactly (not a drive
path, or with `*`, brackets or quotes in it) gets no rule; the question then shows as a card in
Chat, which answers it as any permission prompt. The app uses the
new UUID for `marks.json` provenance. It never resumes or modifies the source transcript.

The new session name is independent of the OpenCode run title (“Claude Switch handover”) and
of the Markdown, whose first heading stays `## Goal`. The suggested name is the source's
Switch display name (local custom name, then indexed title), kept as it is: the new session keeps
the session's name, and the old one is marked as handed over, so the list still tells the two
apart. Endings ` · continued` and ` · continued N` that earlier versions added are removed
(`compact_open::names::suggest`), so they no longer pile up; no number is added and no other name
is consulted. The preview can edit the name; an untouched suggestion is recomputed from the
current display name before opening. Claude Code's documented `--name` carries the title as one
native option before `--`; Switch uses it as the initial tab label and reads native custom-title
records on scan. `marks.json` records the launch name under the new UUID with the provenance (a
failed spawn rolls both back); suggestions do not read it, as two sessions may share a name.

**Settings → Handovers** holds, in order: **Where it continues** (**This tab, fresh session**, the
default, **This tab, same session**, or **A new tab**; `compact.continueIn` stays `"thisTab"` or
`"newTab"` for backward compatibility with older builds, paired with `compact.compactInPlace`),
**Summary written by**, the three focus texts, **New chat starts as** (new tabs only: a session
continued in place keeps its process and agent), then **Hand over automatically**, **Hand over at**
(token steps from 150K to 1M, percentages 25–70 %, or **Just before Claude Code would compact**),
read only, **Claude Code's own compaction**, then **Automatic handover moment**, **Offer a handover
after a long idle**, **Idle handover from**, **Remove a handed-over session once its successor is
done** and **OpenCode provider consents** (**Forget consents**). **Default focus text**, **Focus for
coordination** and **Focus for non-code work** are the three picked focus texts (see above); each
is built in until edited, saved as typed (`compact.focus`, at most 4,000 characters, control
characters dropped), and its **Reset**, an emptied box, or the built-in text itself go back to the
built-in text.

**This tab, same session** skips summarizing and `/clear` altogether: it types `/compact` through
the same terminal slash-command gate (same quiet-input checks, retries and stop rules, no wait on
background jobs), shows a minimal **Compacting** card, and completes once the session's JSONL
records a `compact_boundary` after the command was typed (extending past the 5-minute idle cap while
Claude Code still shows a working indicator, or stopped showing it less than 5 seconds ago, up to 20
minutes; a boundary that lands in that time still completes it). A compaction that finishes after
the 20-minute cap is picked up late: the watcher re-arms and the hook files are removed as above,
but no continue message is sent. The session ID stays unchanged (so
Chrome tab groups and background jobs remain attached, and no successor/divider/link is recorded), a
start-log line notes the compaction, and the auto-handover watcher re-arms for the same session
using post-compaction context and a growth guard so it does not fire again immediately. After an
automatic compaction (threshold, `ROLLOVER: READY`, hard-limit force, or accepted idle offer),
Switch sends `"Compaction finished. Continue where you left off."` once through the usual Chat gate
(no draft, quiet empty prompt, exact echo before Enter, never twice); if the user has typed
something or the send fails, Switch notes it on the card and does not retry in a loop. Terminal
input after `/compact`'s Enter, or a message record at or past where `/compact` was typed, counts
as typed: Claude Code queues a message sent during compaction and submits it right after the
boundary, and the continue message must not go on top of it. Manual
compactions (dialog, chip, `/switch-compact`) send nothing afterwards. JSON/stream tabs fall back to
**This tab, fresh session**.

The editor's **Agent** picker is CLI-only. **Settings → Handovers → New chat starts as** is a
choice, not a text box: **None (plain Claude)** first, then the agents every account has in its own
`agents/` and its user-scope plugins (read when the page opens, local files only), each labelled
with the accounts that have it when the accounts differ. A saved name that no account has is shown
as “(missing)” until another is chosen. Saving goes through the handover settings lock and leaves
provider consent alone. **Summary written by** offers Claude (Haiku) first and then the OpenCode
models this window last listed; choosing one is the yes to OpenCode (`helpers.handover`, with the
model in `compact.model`) and is tested with one short call. The handover dialog also lists the native
endpoints' models as writers. They and the native **Goal reviewer** and **Permission reviewer** are named
as in the native picker (`choices::for_requests`), never as a faster version, and with a floating Claude
alias only while it is the saved one. The two are separate settings: one is
a Claude Code agent, the other who writes the summary. **None** adds no flag. A configured name is
preselected but passed only if the target account and launch folder's catalog has it: the dialog
and `compact --open` read that catalog before launching (the dialog even when its picker was
never opened) and otherwise start plain Claude with a notice, instead of a launch that Claude
Code refuses with `--agent '<name>' not found`. An explicit `--agent` or an agent picked in the
dialog is passed as given. A manual handover (the dialog, `/switch-compact`, `compact --open`) into a new tab first keeps
the agent the session ran as: Claude Code records `--agent` in the transcript as an `agent-setting`
record (last one wins), and that name is preselected before the Settings default and checked the
same way. Where the target account and folder lack it, the new chat starts as plain Claude and the
dialog (or the command's notice) says so; the dialog's line under the choices also says
that continuing in place keeps it with the process. An agent that discovery cannot see (a built-in or managed one, or one
defined only by `--agents` JSON) is dropped the same way, with the notice. The record is looked
for backwards from the transcript's end (at most 64 MiB), so a later change wins over an older one.
An automatic handover into a new tab picks the agent the same way. A stop because a JSON tab was
not at rest counts against the automatic handover's retries, after which it asks. JSON tabs pass
`--agent` as the terminal does. The review's **Open in JSON mode** box (Alt+J, just before the delete
box) is New session's: shown only while Settings › Claude tabs › Chat talks to Claude Code through the terminal,
off each time the dialog opens, never saved; with it ticked a handover that opens a new tab opens it
as a one-off JSON tab through the same path (same checks, and the terminal with its reason when it
cannot be one). With in place it is quiet ("new tab only"). The Review
handover window after a background handover is the same dialog, so it has the box too. Built-in and managed agents are not in the catalog, so they cannot be
the Settings default (they can still be named with `--agent`). Changing the target account
resets to the configured default. A selected custom agent adds
`--agent <name>` before the first-prompt separator. Discovery runs read-only from that account's
`agents/` and the launch project's `.claude/agents/`; project definitions take precedence.
The reader keeps bounded frontmatter names and descriptions, not agent prompts. It also offers
agents in standard `agents/` directories of unambiguous, explicitly enabled version-2 plugin
cache installs. It does not guess at managed policy, custom manifest paths or registry formats.
Discovery does not start Claude. The documented Desktop launch path takes neither an agent
flag nor a first prompt, so the handover editor continues to open new sessions in the CLI.

The CLI runs headlessly for `--print` (the default) and writes the handover only to stdout unless
`--save` is supplied. Explicit `--open` keeps the handover and hands the request to the running
Claude Switch window, which opens the tab beside the source session's tab when one of its tabs
runs it (otherwise at the end). It does not come to the front, nor does a background handover's
notice (owner, 2026-12-02: a handover took the keyboard from whatever the user was doing, other
apps included): a window in front shows it in its info bar, one behind flashes its taskbar
button, and one hidden in the tray also says it in a tray notice. Only what the user starts in the
window itself brings it forward. The channel is one per-user named pipe,
`\\.\pipe\claude-switch-handover-<user SID>`: it is owned by that SID and its DACL grants only
that SID, remote clients are rejected, and only the first instance can be created. A window
claims the name at startup before it restores any tabs, so of two windows starting together only
one restores the saved tabs; a window started for a handover that finds the name taken forwards
the request and exits, and requests sent before the holder serves wait in the pipe. The client
checks that the pipe object's owner is its own SID before writing (another user cannot create
the name with that owner) and allows identification, not impersonation. The server accepts only
a client running as the same user at an integrity level no lower than its own, so a normal
process cannot steer an elevated window; an elevated window also labels the pipe High with
no-write-up. A client has 5 seconds to write its request, repeated connect errors back off, and a
window that cannot create the channel says so. Known limit: another local user can create the
name first (a pipe name is first come). The owner check then stops every client from writing to
it, so no request leaks, but each window starts as a second window: it restores no tabs and
handovers sent with `--open` fail. That is a local denial of service only, needs a second local
account, and is not worked around. It carries two
request kinds. A handover is a versioned list of the same validated words as the window arguments (session
ID, account, saved handover file name, optional agent, optional hex-encoded title), at most 2 KiB,
decoded and revalidated by the window, which then continues in place when one of its tabs runs
the session (see "Continuing in place"; with `--as`, only a tab of that account) and otherwise
opens only an app-owned saved handover in a new tab. The answer is `continuing`, `opened`, `shown:` and
the window's error when the window has put it on screen (its own refusal, or an error notice for a
request it could not decode or load), or `failed:` and a reason nobody has seen yet: the window was
closing, or its own 30-second wait ran out. That wait is settled with a ticket the window must take
before acting on the request: when the window has not taken it, the pipe thread cancels it and
answers that the handover was not opened (the window then drops it); when the window has taken it,
the thread waits 3 seconds more and otherwise answers that the outcome is unknown and the tab may
still open. An answer the client cannot read counts as not shown. A notice is a version line, `claude-switch-handover-failed-1` (shown as an error notice) or
`claude-switch-handover-note-1` (an info notice), then one line of at most 1,500 bytes with no
control characters; it brings the window to the front, acts on nothing, and the answer is `shown`. A client that gets no answer (refused, busy,
closed or timed out) knows the window may have shown nothing. When no window listens, the CLI starts Claude Switch
itself as the normal window (saved tabs, then the handover tab), which first offers the request
to a window that started meanwhile. On Windows, that window is
ShellExecuted through a fixed non-interactive PowerShell bootstrap run without a console window, so it
cannot keep the caller's output pipes open; only the executable path and validated identifiers
reach the bootstrap.
`compact --open --agent <name>` overrides the Settings default. The agent option is rejected
with `--print`. The resolved agent is passed to the new Switch window as a separate
word and revalidated there, then passed to Claude Code before `--`. The CLI, picker, and settings
use the same rule: 1–128 ASCII characters, colon-separated segments starting with a letter or
digit and continuing with letters, digits, hyphens or underscores. If no name is resolved, the
launch is unchanged. The plugin's first-word `agent:<name>` uses the same rule; it passes focus
via a newly created UTF-8 temp file, never by interpolating arguments into shell code.
`compact --open --name <title>` overrides the continuation title, not the agent or first prompt.
The optional title is encoded as bounded UTF-8 hex for the fixed bootstrap and revalidated by
the new window; absent a title, it uses the same index-based suggestion as the dialog. A title
must be nonempty, single-line text of at most 200 UTF-16 units, with no control characters.
The plugin doesn't supply this option and its focus text is never interpreted as a title.
`--open` waits up to 30 seconds for the window to acknowledge creating the tab. On timeout
the outcome is unknown: check for the tab before retrying. Tab creation is not
confirmation that the CLI accepted the prompt or remained running. Exit codes are 0 for success,
1 for runtime errors and 2 for usage errors. `--demo` uses synthetic text and model IDs; it sends no
handover request and launches no Claude process.

`compact --open --background` (what `/switch-compact` runs) returns within seconds so the chat
that asked is not blocked, and nothing about the outcome goes back into that chat as a tool
result its agent could act on. It runs the quick checks first (provider consent, OpenCode, the
session, the account; an error there is the command's one line), reads the focus file at once
(the plugin removes it when the command returns), refuses a job over 256 KiB (focus text full of control
characters can pass 64,000 bytes when escaped) with a clear line, and writes a job, the same options as words
with the session fixed to the ID found, the focus text and the session's name, to a new
app-named file `cs-handover-job-<pid>-<nanos>.json` in the user's temporary folder. It then starts
`claude-switch compact --background-job <that name>` through the same fixed PowerShell
ShellExecute bootstrap as the handover window: a GUI process with no console window and none of
the caller's handles, so the caller's shell call ends and the process is not its child. When
the bootstrap fails, the job is removed and the command fails; when it runs out of its 30 seconds,
Windows may already have started the process, so the job stays and the line says the handover may
have started and to check Switch before retrying. That
process reads and removes the job, parses its words with the same parser and limits as typed
options (a job cannot name a file, a working folder or another job), and runs `compact --open`.
Success shows as the tab or the continuation in place. A failure the window answered with `shown:` is already
on screen; any other failure (a `failed:` answer included) (the transcript, the summary, no answer from the window, the new
window not confirming) goes to the running window as a failure notice, and when no window takes
it, to a message box. When the Settings default agent was dropped for a new tab, the same
sentence the foreground prints (the agent was not found for that account, so the new chat starts
as plain Claude) goes to the window as an info notice, or to an information message box. A job
file stays behind only if that process dies before reading it; each Claude Switch window start
(not `--demo`) removes, off the startup path, plain files in the temporary folder whose names match
the job pattern exactly and that are more than a day old, and nothing else.

Setup's optional **Add Claude Switch to PATH** task is checked by default. It appends the install
folder to `HKCU\Environment\Path` without changing the existing value type or claiming an
equivalent pre-existing entry. It records its own additions separately. Uninstall removes only
an unambiguous exact match for a recorded addition and preserves other entries and edits. A
previously missing value is removed again if Setup's entry is still the only one. Both paths
broadcast `WM_SETTINGCHANGE` after a change; already-open shells keep their inherited environment.
Setup checks for intervening edits before writing; Windows does not provide an atomic
compare-and-swap for this value. An interruption after append but before recording ownership can
leave an untracked entry rather than let uninstall claim an entry it cannot prove it added.
The plugin retains its fallback to the default per-user installation.

### Writing in the background

**Hand over…** (session menu, palette, details pane, tab menu, the usage pop-up's offer and
Automatic handover's **Ask first**, which all open the same dialog) keeps its setup step: model,
account, focus and provider consent, all checked as before. **Hand over** (or **Allow and hand over**) starts the worker and closes the dialog at once; the dialog itself, with every choice
made in it, waits while the model writes, so the app can be used meanwhile. Several handovers can
be written at once, one a session: asking again for a session whose handover is being written says
so, and one that is written or failed opens instead.

When it is written, the same **Review handover** window opens by itself with the result, as soon as
nothing modal is open (a dialog, Settings, a confirmation, a menu, the palette, the accounts list or
the usage pop-up) and the keyboard has not been used anywhere in the app for 1.5 seconds, so
someone typing a sentence goes on typing where they are; several open one after another, in the
order they finished. It opens over the Chat composer or a terminal with the dialog focused, not its
editor or name field: typing edits nothing until a click in one of them, or Tab (to the name
field). For its first 300 ms it also ignores keys, typed text and clicks that would
start a continuation or change the deletion choice, so a key already on its way cannot act in it.
After that, Enter still does nothing until Tab or a click has put the focus on a button, and a held,
repeating Enter never acts in this window.
The name and editable summary take the full width. **Continue in** chooses Claude, Native or Codex;
choosing a destination or a model does not start it. Claude shows the account and the available
CLI or Desktop options; Native shows its model. Copy, Save as and ChatGPT (when installed) stay
separate and fold behind a menu in narrow windows. Only Claude CLI offers to delete the original,
and the existing checks still wait for delivery before deleting anything. When the window is not in front, its
taskbar button flashes (and, when it is hidden in the notification area, a notice says the handover
is ready); it never takes the focus from another program.

The Sessions column shows a strip between its filter chips and the list, taking no room when empty:
**Writing handover · 0:42 · <session>** with a spinner and **Cancel** (which stops the worker), a
failure in the danger colour with its reason on a second line and **Retry** (which starts again with
the same choices, through the consent check; when consent is needed again the dialog opens), and
**Handover ready · <session>** with **Review** and ✕ for a review closed with Cancel or Esc without
acting on it (✕ discards it). More than two fold into one line ("3 handovers · 1 being written ·
1 ready · 1 failed") with **Show**/**Hide**. The session's details pane has the same entry beside
**Handovers…**. A failure while a terminal tab is shown also puts up the error bar with **Retry**.

A written handover is saved the moment it arrives, before its review opens, in the same folder and
under the same name as a kept one (`compact::save_unopened`). Switch writes the `<name>.unopened`
mark, containing the window's lock name, before it publishes the Markdown file. A crash between
those steps can leave a mark without a handover, but never a finished file without its mark.
The sweep checks for a missing file under the same lock as the publisher. Retention skips marked
handovers, even when another window saves twenty later revisions. The handover is listed under the session's
**Handovers…** at once, and the model's work survives a crash. Open keeps that same
file when the text was not edited (an edited text is kept as a new file and the arrival copy is
deleted) and removes the mark. Back returns to setup without throwing away the summary or its
edits; **Return to review** brings them back. There Tab goes from the focus box to Return to review
and Hand over, and Ctrl+Enter alone writes nothing, since a new summary replaces the edited one.
**Review** in the strip shows the written review even when it was left from the setup step. Closing
the review leaves it in the strip, also with Cancel or Esc while its text is being saved or Claude
Desktop is opening. The save then still ends but starts nothing. An opening of Claude Desktop goes on.
When it succeeds, the review closes for good only if its text and name are still the ones handed over
and nothing else of it runs; otherwise it stays, says that Desktop opened with the earlier text, and
its edits are saved as an unopened handover, in the file of one saved since or in its place. When it
fails the review says why. Until then a second opening of Claude Desktop is refused and leaves the
first one's text on the clipboard. ✕ in the strip
discards its copy. A handover written again replaces the unopened copy of
the one before only after the replacement is saved. Canceling that writing, or dismissing its
failure, in the strip puts the earlier review back there with its edits. Only a file of the handover folder that
still has its mark is deleted.

A handover that continues in the same tab is not delivered when Open is clicked: the tab still has
to take `/clear`, follow Claude Code to the new session and get the text as its first message. Its
kept file therefore stays marked (or is marked, for an automatic handover) until that first message
is taken, or until the handover stops with its notice, which names the file. A handover opened in a
new tab (manual, automatic, or CLI — including a JSON tab deferred behind folder approval or a failed
start) follows the same lifecycle: `LaunchFollow` keeps the saved note path, the exact saved revision
stays marked unopened until the new session's transcript is confirmed (`finish_launched_handovers`),
and a failed or abandoned launch restores the mark alongside rolling back session provenance. A crash
in between leaves the mark, so the next start offers that handover again instead of leaving it
unmentioned among the kept ones (`compact::mark_unopened`, `AppState::in_place_settled`). A handover
that ends with its tab (closing the tab while the window goes on) is settled the same way: the file
is kept and no longer marked. The limit of 20 revisions never removes a marked file; it can be pruned
on a later save once the mark is gone.

Switch checks that a manually kept file can be marked before starting `/clear`. Closing a tab or
window saves a current automatic summary that was waiting to start. On exit this includes a
finished worker whose result has not reached the tab yet. If the handover folder is
busy when a tab closes, the window keeps the text in memory and tries the save again on exit.
If that save fails, the window stays open. Recovery offers a file to review; it does not send it.

The handover does not type or enter `/clear` while the keyboard is in the terminal drawer of
the tab in front (`Chat::drawer_focus`; the gate writes nothing to that tab then). A handover in
the tab in front takes the keyboard from the drawer when it starts (`ready_in_place_tab`; the
skill is typed there, in a tab that already shows Chat) and does not type `/clear` while the
drawer has it again (its deadline names that reason). A tab behind has no keyboard to take: its
drawer is left as it was, and the gate writes to it as to any tab behind. When the user comes
back to that tab while the job runs (it was behind at the job's last tick), the keyboard leaves
its drawer then (`in_place_front`): it may have stayed there since the skill was typed, and the
gate would otherwise stop writing to the tab now in front and the job stop for no reason of the
user's (review of 3d0bbf0f). A click into the drawer after that is the user's own: before
`/clear` it stops the job at the deadline as above; after `/clear` it holds the job (below). Once `/clear` is typed the session is untouched until its Enter, so that wait is
bounded: if the gate has not entered it within `ENTER_WAIT` (20 s, held time not counted) the
handover stops and the notice names the saved file. Only the gate's exact line can be taken
back (Ctrl+U); other text is left alone. That withdrawal does not move keyboard focus. A split
or space-padded `/clear` does not count as the command Switch typed. A job's `/clear`
in the gate's hands is advanced even when Chat is switched off meanwhile. If another input or
an unreadable screen prevents safe take-back, Switch stops without clearing that input.
The transcript check of an automatic summary (`covers`) is not involved
for a handover saved by the skill: it has no basis to compare.

A mark names the window that wrote it: its first line is the name of a lock file in the handover folder
(`window-<process id>-<time>.lock`) that the window holds for as long as it runs. A handover whose
window still runs is that window's to offer, in its strip or in the tab that is delivering it, so
a window that starts meanwhile and becomes the first one does not offer it too
(`compact::unopened_left`). Closing the window removes its lock, and Windows frees it when the
process ends any other way; the handovers it left are then offered at the next start, and the
locks of ended windows are removed there. A mark without a name (an older build's) is offered as
before.

When a review is opened in the ChatGPT app (`shell_open.rs`, off the window thread) or Codex CLI, the exact
submitted text is saved marked unopened before the launch is queued (`compact_open::keep_unopened`),
replacing from the current unopened revision (`self.arrived`, falling back to `self.saved`) so a failed
alternate opening such as a native tab cannot orphan the original unopened mark. Only an `on_ok` callback
on the shell worker settles the ChatGPT mark (`compact::settle_opened`); a shell
refusal leaves the newest text offered on the next start. When an edit replaces an earlier revision of
the same review (`compact::save_unopened_replacing`), the new revision's mark carries the flat list of
all earlier kept filenames of the same session that this review has replaced (`covers:<filename.md>`
lines after the owner line), written atomically before the earlier marks are retired under the same
retention lock. Because the list is flat rather than a chain, retrying an unchanged recovered handover
(`compact::mark_unopened` preserves `covers:`) or editing again never loses an earlier revision, and
settling the newest revision retires any leftover marks of that review without touching an unrelated
older review of the same session or any entry naming another session or an unexpected file.

Closing the window while a handover is being written or a written one has not been opened asks
first (with the terminal tabs' line when tabs run) and says what happens: one being written is
canceled, and a written one that was not opened is kept and offered again next time. An open
review is moved to the strip before the confirmation, so it is still there when you stay. After
the first scan of the next start (a first window only), each handover still marked unopened whose
session is indexed (of several of one session, the newest) comes back into the strip as **Handover ready** with **Review** and ✕, as a
review closed without acting on it, and a toast says so. Nothing is opened, sent or cleared by
itself; Review shows it, ✕ deletes it. A handover whose session is no longer indexed stays under
the folder's files only.

### Automatic handover instead of compaction

**Settings → Handovers → Hand over automatically** is Off (the default), Ask first or Automatic.
It applies only to the CLI tabs Claude Switch starts from then on; nothing outside the app
changes (no plugin hook, no global or account setting; only the agent-chosen handover gives its own
tabs two hooks through `--settings`, below). While it is on, those tabs start Claude
Code with `DISABLE_AUTO_COMPACT=1` in that process's environment only, which per Claude Code's
docs turns off automatic (and idle) compaction and keeps manual `/compact`. Tabs started while it
was off keep Claude Code's compaction and are not watched; once the setting is on, each such tab
says so once in its composer ("This tab still has Claude Code's own compaction: it started before
automatic handover was on. Close and reopen it to have Switch hand it over instead.", with
Dismiss): Claude Code reads the variable only when it starts, so only a new process can be
watched. It is the composer's last notice, shown only at rest with nothing queued, staged or
running, so a send's status and its Cancel, Send now and Stop never wait behind it; with the
setting Off it is taken back, and said again once the setting is on. JSON tabs get it the same way
(a stream tab started before the setting is as unwatched). A tab started with compaction off
stays watched for as long as it runs, whatever the setting is later: switching to Off then makes
it ask first, since nothing else keeps its context in bounds. Sign-in tabs never get it.

A worker reads each watched tab's verified transcript tail (512 KiB, at most every 5 seconds and
only when the file changed) for the last request's context size (input plus cache tokens, as the
Chat view's context chip), the model and whether the turn has ended with no tool pending. The
threshold, the hard point, is **Hand over at** (below): a token count, a percentage of **the model's
whole context window** (owner, 2026-12-01, "make it simple"), or where Claude Code would have
compacted, as far as Switch can read it.
The whole context window is 1M for `[1m]` models and, per the model docs, Fable, Sonnet 5+, Haiku
5.5+ and Opus 4.7+ (unless `CLAUDE_CODE_DISABLE_1M_CONTEXT` is enabled and the context has not
passed 200K), 200K otherwise, and 1M once the context is past 200K or when a compaction window
above 200K is configured for the model (Claude Code can compact there only with a long context,
and a transcript can omit `[1m]`); the compaction window's size is not the scale
(`auto_handover::model_window`). The percentage counts from the
whole window because a point counted from the compaction window came far earlier than the number
said. A window started with a percentage saved by 0.1.11 or older, which counted that way, is told
so once (`compact.auto.scaleTold`; the number itself is kept); a percentage chosen in Settings since
is on the new scale and marks itself told
([history](DESIGN-HISTORY.md#the-scales-of-automatic-handover)). The page shows
where the point lands for a 1M and a 200K model ("Opus 5.5 400K · Sonnet 4.6
80K"), and the start log and the notices name it the same way ("40% of Opus 5.5's 1M = 400K").

**Hand over at** (`compact.auto.by` with `compact.auto.tokens` or `compact.auto.percent`; owner,
2026-12-07) is a token count by default, 250K, capped at 95 % of a smaller model's window; a
percentage of the model's whole context (25 to 95 %; lower would hand over a 200K model at a fresh session's size) or Claude Code's own point can be chosen
instead. An older file's valid percentage is kept; one out of range is the default. Nothing starts before the point: there is no earlier soft point, as one
started handovers while subagents still ran. A handover that
started for a session and was dropped or stopped is not started or offered again until the
context has grown (`TabAuto::regrow`), so the same session does not hand over three times in
eight minutes. The start log names the setting that decided ("set 250K of Opus 5.5's 1M").

**Per-tab handover overrides** (owner, 2026-12-14, extended 2026-12-18). Any Claude tab can
override both the global **Hand over at** point (`TabAuto::point`, `Option<HardPoint>`) and **Where
it continues** (`TabAuto::continue_in`, `Option<ContinueIn>`) from the tab's context menu (**Hand
over at…**), the command palette (**Hand over at…**), or by right-clicking the Context chip in
Chat. The popup names the tab's model, window and current usage in its header, offers **Use
Settings › Handovers** (clears the override, showing the global value and any model cap) and
model-specific labels and hints for tokens, percentages, **Just before Claude Code would compact**
(read live from the tab's account limits), and **Where it continues**. When set, the overrides
replace the global settings for that tab, and changing the global setting leaves overridden tabs
alone. The Chat Context chip shows the point override beside the token count (e.g., `120K / 400K`)
with an accent highlight, and both the Context chip tooltip and the tab tooltip note overrides.
Both overrides follow the tab across its own handover (both in place and into a new successor tab),
across sleep/wake relaunches, and across saved/restored tabs (`handoverPoint` and
`handoverContinueIn` in `terminal-tabs.json`).

**Claude Code's own compaction** reads `autoCompactEnabled` from the current account's
`.claude.json` (**Off** when false, else **On**) and shows in its help where Claude Code would
compact for Opus from the account's live limits (its compaction window, override, or defaults),
without naming the account. It matters only in tabs started without automatic handover:
Switch's own tabs run with Claude Code's compaction off, so it cannot come first there, and
Switch does not change the accounts' `settings.json` for it (the agreed option of raising
`autoCompactWindow` to 1M where it would interfere was left: no watched tab can be interfered
with). Where Claude Code would have compacted is read as follows. Claude Code 2.1.332 resolves `CLAUDE_CODE_AUTO_COMPACT_WINDOW` first (the account's
`settings.json` `env` first, then Switch's inherited environment), then that file's
`modelSettings.<model>.autoCompactWindow`, then its top-level `autoCompactWindow`. The transcript
model's literal key wins when it has a valid value, then the canonical key, then the first
matching spelling (including dated, `[1m]`, Bedrock and Vertex spellings). Claude Code resolves
alias keys against its active model defaults. Switch resolves `opus`, `best` (Opus), `sonnet`,
`opusplan` (Sonnet), `haiku` and `fable` from the account's `ANTHROPIC_DEFAULT_*_MODEL` environment
overrides or the defaults of 2.1.354 on the Anthropic API (Opus 5.6, Sonnet 5.6, Haiku 5.5, Fable
5.2). It does not resolve live provider/account routes or read other settings scopes. Per-model `"auto"` skips the top-level setting. A positive environment window
below 100K is raised to 100K; settings values below 100K are ignored. A configured window is capped
at 1M unless `CLAUDE_CODE_DISABLE_1M_CONTEXT` is enabled and the context has not passed 200K.
The switch uses Claude Code's trimmed, case-insensitive `1`, `true`, `yes`, or `on`. A context
already above 200K proves the session is long; a transcript model ID that omits `[1m]` does not
lower the configured cap either.
Without a configured window Switch uses 400K for models with a native 1M window (Fable, Sonnet 5+,
Haiku 5.5+, Opus 4.7+), with or without `[1m]`, Claude Code's own default since 2.1.334; 1M for
those with `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` set and for other `[1m]` models; 200K otherwise or with
`CLAUDE_CODE_DISABLE_1M_CONTEXT`. A context already past the window raises only the scale shown, never the
point or the hard limit, so a turn that runs on does not push them ahead of itself. Claude Code compacts about 33K before the end of the window (its docs:
near 367K of 400K and 967K of 1M); the point is that, or 95 % of the window where that is less, so
that the next turn cannot overflow while compaction is off. The percentage override only lowers it.
A per-session `/autocompact` or `--autocompact` is not visible to Switch.

Once past the threshold and after the turn has ended, **Ask first** opens the handover dialog for
that tab (same account preselected) with a notice, never over another dialog or menu (it asks
again at the next poll). **Automatic** makes the handover with the configured writer
(**Summary written by**) and the focus from the transcript or, without one, the picked focus, keeps it like any opened handover, and
continues in the same Claude Code process by default. With **A new tab** it opens the chat beside
the old tab in the same account, with the Settings default agent if that account and folder have
it. An OpenCode writer needs that provider's consent already recorded; without it, or when it fails,
Claude writes instead and the notice says why. Either way it happens once per session in a tab. An
automatic handover whose summary could not be written by any writer, or whose chat went on
meanwhile, is tried again by itself (see "How it lands" below). If its transcript cannot be read, or it cannot open or continue at
all, the notice says why and that tab is watched again, asking with the dialog from then on instead
of trying by itself. When the tab's account is known to be out of usage (the
tab stopped on its limit, its usage reads 100% for the session or week, or Claude refused a summary
for it; with paid extra usage left, 100% says nothing and only Claude's refusal counts), nothing is tried on it (`auto_handover/usage.rs`): the dialog opens with the signed-in
account that has the most usage left, and only that one writes. An account known to be out is never
chosen, nor one with only paid extra usage left. With none left the handover waits, or where Switch asks first the
dialog opens with no account chosen. A dialog nobody named an account for passes over a current account with only paid
extra usage left in the same way, a native tab's summary does not use one, and `claude-switch compact` without
`--as` then takes the account the session runs as or asks for a name. Chosen by hand such an account is used; its row
says "uses paid extra usage". The account a tab already runs as stays its own. When a writer preparing a summary ahead of time
reports a limit, Switch remembers it for the writer's account. The question waits until the
handover is due. Before an automatic summary that would continue in
place is paid for, Switch checks what only that tab shows and would hold its `/clear` (review
C1, 2026-12-03): a draft, a picture or a send in its message box (a JSON tab: a draft), a
subagent's conversation open in it, and, after a handover there stopped for it, the tab showing
its terminal (Chat off alone is no reason: the handover turns Chat on in its tab). While one is
there nothing is paid for: the transcript is read again at the next poll, the tab's mark says
"Automatic handover waiting" and what for, and a notice says so once per reason (a toast in the
tab in front, a notice naming the session for a tab behind). An automatic in-place handover that
stops before `/clear` only for one of these in a tab behind (the user, in another tab, could not
see it) does not turn the tab to asking first: the tab is watched again automatically, the
notice says so, and the next one waits for that before it is paid for. Its summary, saved, is
kept for that next try: once nothing holds it, the handover continues with it while the
session's transcript is still as it saw it (checked before `/clear` as a saved automatic summary
is); for a session that changed since, what came in is added to it. One that goes stale after it
was taken up, before its `/clear`, is tried again the same way, never asked about with the dialog
from then on (review round 2, H3). In the tab in front such a
stop asks with the dialog from then on, as before. Before summarizing unattended, Switch checks for
background subagents, shells, MCP tasks, workflows and any other task Claude Code reports as
launched asynchronously (`status: async_launched` with a task id, as a remote agent's would be)
in the verified main transcript, including launches that have fallen out of the context tail.
It starts at the transcript's pre-launch length for a known resume, at attachment for a session
followed in the terminal, or at zero for a fresh session. Launches before this boundary belonged to an earlier attachment and are not replayed.
The worker scans incrementally (up to 2 GiB per transcript, 48 MiB per record), yielding between
records when its three-second slice expires. It keeps the byte cursor and open tasks for the
next poll, including when a dialog or another summary delays handover. A replaced transcript
starts a conservative fresh scan (from the work carried over from a left session, if any).

When the tab's process leaves a session for another (`/clear`, `/resume`, an in-place
handover), its background work keeps running and reports into the new session: the owner's
transcripts show shells, agents and MCP tasks launched before a `/clear` notifying the session
after it, and Claude Code reporting a shell that outlived its process as stopped. So each
attachment records its verified transcript with its boundary, and the new attachment first reads
the left transcripts to their end (each from its own boundary, oldest first) and starts with
what is still open there. The left transcript is opened at the switch, or its scan taken over
with the progress made so far, so a delete afterwards (Switch's own, after an in-place handover)
does not stop it being read. The worker reads them on every poll for every tab started with
compaction off (in any handover mode, due or not, verified or not, before sampling it),
so each is read once and its file closed. Several switches before that keep one flat list of at
most four; one dropped beyond that makes the newest attachment unverified. A left transcript
that cannot be opened (gone before the switch) or read to its end, wherever it is in the list,
leaves what it launched unknown. One that ends in a record Claude Code is still writing (no final
newline yet) is not lost: it counts as still being checked and is read again on the next poll,
and only 20 seconds without any progress make it lost (a record that grew, or a new one begun,
since the last poll starts the 20 seconds again). For a lost one, that work may still report into every later session of the
process, so the background journal stays uncertain across its later attachments. Automatic
handover into a new process pauses after the wait below and offers the manual command.
An in-place handover can proceed with that uncertainty. A new process starts with an empty journal.

**Owner's decision, 2026-12-03.** Once the main agent ends a turn with an eligible
`ROLLOVER: READY`, Switch starts the in-place handover at that turn end, including when a
subagent, shell, MCP task, workflow or other asynchronous task is still running. An answer to
a requested note and the fixed hard point follow the same rule. Terminal
and JSON tabs send `/clear` to the existing process. The background journal carries the known
open jobs to the new attachment. Switch still requires a verified source transcript and waits
while the scan is in progress. It keeps the chosen destination while making the summary.
The owner tried it the same day: a manual in-place handover with subagents running, and the
subagents and the main agent went on in the new session as before.

A matching terminal notification or task result closes a background job. A system or enveloped
task notification that names no call closes only an agent run that began before it (by the
records' times), so a report about an earlier run leaves a run revived by **SendMessage** open;
without times it closes the run. An agent launch with no structured result counts when it ran
in the background or its first text block starts with Claude Code's exact "Async agent launched
successfully." and names the agent on an `agentId:` line in that same block; a foreground
answer that only starts like it is not a launch. A successful
**TaskStop** closes the named task even without a notification. Shell calls moved automatically
by Claude Code count as background work even without an output path. An ordinary foreground
command whose structured result names no task cannot create a task just by printing a launch notice. A "completed" notification
saying an agent is waiting on its own background work leaves it open; a successful **SendMessage**
that resumes an agent starts a new run. For a handover into another process, the tab shows what Switch is waiting for, and
a new eligible poll resumes automatic handover when the work is closed. It waits up to two minutes
while over the threshold, then marks the handover paused and offers the manual command if work is
still open or couldn't be checked. An unchanged transcript is checked again at the deadline but
not repeatedly rescanned after that. Watching for changes remains on, so a late notification can
still unblock unattended handover.
If the transcript changes before the summary request, before opening, or while waiting to send
automatic `/clear`, Switch resamples it rather than continuing on the old snapshot. The check
uses the session's own transcript file. Once a summary is made, a change means conversation
past the summary's offset: Claude Code appends bookkeeping while idle (the owner's transcripts
show cost, last-prompt, title, hook and turn-duration, away-summary, snapshot and context
records after the last turn), and those alone do not count. A user or assistant record, a
queued item, a compaction, a queued command, an incomplete or unreadable record (looked at
again up to four times, 10 ms apart; a file left ending mid-record is waited for once, not at
every check), a kind Switch
does not know, a shorter file, a file of the same size with a new modification time (written
again), or more than 8 MiB appended all count as a change
(`file-history-delta`, `call-started` and `permission_retry` records among them: the first two
announce a call that is running, the owner's transcripts never show them after a turn, and a
permission retry carries text Claude hears at the next prompt).
What each record type is stands in one place, `core::records`, for this check, the cleanup of
handed-over sessions, Clean up duplicates and the check of an account copy. They ask different
things of it: a new title or hook output adds nothing to the conversation, so a summary still
holds, but a copy without it is not whole; `progress` says a call is running, which a summary does
not cover, while a copy need not hold it. A type missing there is a change and keeps the session;
the compatibility check fails on one (`tools/screen-recorder/README.md`, "Record types").
A record still being written at the end of the file is a change for now only, and nothing
is decided on it: a finished summary waits up to five seconds for it, the in-place step looks
again next tick, a `/clear` not yet typed is not typed, and one already typed waits with its
Enter (until its echo wait ends, which then counts as a change).
What was read is remembered per transcript and summary (the size and modification time read
through), so each appended byte is parsed once, and a change once found stays one: a file seen
shorter, or seen at the same size with a new modification time, never counts as covered again,
even if it then grows with bookkeeping only. Such a rewrite is caught only when a check lands
between it and the next growth; the summary is checked every tick while it is in use, so the
gap is short. What was read is kept for every summary still in use (being made, held, unsaved
or saved in an in-place job, or guarding its `/clear`) and dropped once it is not; beyond 64
pairs, the least recently checked go first. While the tab's identity is being rechecked (the tab has
no session ID meanwhile), an in-place handover waits before `/clear` instead of failing, up to
the step's deadline (whose notice then says the session could not be verified), and a summary
that finishes meanwhile is held for up to 90 seconds.

**How it lands (`auto_handover/landing.rs`, 2026-12-22).** Until then a turn that began while the
summary was written made it count as out of date, and after two such tries Switch stopped: a chat
woken every few minutes by its workers grew from 400K to 794K overnight. Now only the writer's own
sections are paid for, and they are kept (`compact::Finished`, a `.summary` file in the handover
folder, kept up to a week). Switching a tab to another session detaches its summary and leaves
the file for a later return. Each try reads the transcript
again and adds the rest anew: the prompts, files and tasks, what came in after the summary word for
word (`compact::newest`; what a person, a report or the agent said is never cut), and before that
as many recent messages as fit in 15,000 tokens and in one paste; the first of those too long for it
is shortened, and says so. A tool result is copied, at most 6,000 bytes of it, only while the agent
has not spoken since it came in, or when the call failed; any other is one line with its size, since
the agent's next message says what it made of it and the transcript has the rest. In what is copied,
and in the list of shell commands, a value that looks like a credential is withheld and marked
(`compact/withheld.rs`: by the name before it, its place in a URL, a cookie, `curl -u` or `.netrc`,
known key prefixes, a private key's frame). That is a precaution, not a guarantee: a secret without
such a sign, or one written in a message, is not found.

`transcript::handover::read` is the only reader of a transcript for a handover: the summary's
evidence, the lists and the newest messages are all made from the entries it hands out in one pass.
It follows the active branch as the Chat view does (`transcript/active.rs`), so a turn undone by a
rewind is in no part of a handover. What Switch itself sent (a goal's reminder, the ask for a note)
is left out. An instruction delivered in a queued attachment is a prompt too. Its place in the
queue counts even when its text is empty. Claude Code's own records (`isMeta`, a skill's text, a command's output) are named as
such, shortened, and do not count towards the size that makes a new summary due. A second copy of a
report is left out only when its text and task match. So a chat
that went on costs nothing: it is tried again ten seconds later, at the end of its turn, for as long
as it is past its point. The tab's mark says why it waits, and `handover-starts.log` has a
`not continued` line with the reason (the same one at most every ten minutes).

A new summary is written when there is none, when more than 60,000 characters came in since the
last one, or when the conversation is another one now (Claude Code compacted it, the transcript no
longer begins as the summary read it, or a rewind undid work the summary covers). The agent's note
goes with it if its turn is gone too. Pauses between them grow: 2, 4, 8, 16, 32 minutes, then an
hour, so a chat that never lands asks for at most five summaries in its first hour and one an hour
after that (a summary is several requests for a long chat; its finished parts are kept). The first is written ahead, from 90 % of
the point on and while the turn runs, and counts among them. At the hard limit the last summary goes
however much came in, and a turn that runs on is stopped although its note is already there. When
the writer fails, the last summary goes with all that came in since; without one, and after three
failures at the hard limit, the same local facts and newest messages go without a summary, under the
agent's note if there is one. A try that failed before anything was paid for waits as long as one
that was. A damaged record is left out once another record follows it, and `handover-starts.log` gets a
`damaged records left out` line. A transcript that cannot be read (its last record is damaged, or one is over 48 MB), or any failure left after that at
the hard limit, is not tried again: the notice says why, and Switch asks with the dialog. After a restart the
kept summary, and the note it was made with when the chat is past its point, are read back by the
polling worker, both only if the transcript still begins as the summary read it (a digest of all of
that, taken while it was read) and none of it was compacted or undone since; the note only if the user
wrote nothing after it. The saved answer's position and text must still match on the active
branch when the handover is assembled. Earlier summary formats lacked this check and the rewind
check, so the reader accepts only version 3. If either file cannot be read just then, nothing is started until the third
look.

There is one note per handover: the newest complete one, with later short ones that only say what
changed under it (`rollover::add_note`); older notes are left out of the messages kept.

An automatic in-place handover also goes on in a minimized window, and after two minutes under a
dialog or menu left open: nobody has to be there for it. That holds for the Reads of its saved
file too, with every check of them as before, and for a minimized window also for the request
for the agent's note. A file of 150 KB takes Claude Code two Reads, and it asks for each (seen with
2.1.355), so every Read of exactly that file is answered, once each, until the first turn ends. A finished summary whose tab closed or went
on to another session, whose program ended, whose identity did not settle or where another handover
is continuing is saved and named, and that tab asks next time. So is one whose in-place start fails
(the tab's identity recheck, marks that cannot be written). Automatic in-place handovers stay in memory until the slash gate is ready, so those
retries leave no saved revisions. If the transcript changes during the save itself, Switch does
not send `/clear` and tries again. If the gate refuses `/clear` after the
save (new output since its check, say), the automatic handover waits for the gate's own retry
up to the step's deadline, as a manual one does, but checks before every try that the session's
transcript is still as the saved summary saw it; if not (the model answered a task result, say),
it is tried again without `/clear`, and the outdated file goes. So is one that met no rest, or no
verified session, until the deadline (two minutes later). Both only while the tab still has the
finished summary: otherwise the file is the only copy, and the handover stops and names it. Every in-place handover hands its own
`/clear` to the gate with a guard for that one write (a `/clear` the user types has none). The
gate checks it in the tick of each write that could run the command, typing the line and its
Enter after the echo: the same job must still be waiting for its `/clear`, and an automatic
one's summary must still cover the session. Before the Enter the box must also hold nothing of
the user's (a draft, a picture, a queued message) and nothing may have been typed in the terminal
or sent from the box since the line's keys: a `/clear` then would leave the user's text to land
in an empty session with no handover, as the step's own rule against clearing under a draft
says. It never holds a guarded `/clear` for its own quiet-prompt wait (the handover's step tries
again instead). A failed check before the Enter takes the typed line back off (only that exact
line, at rest) and stops the handover with the reason; if the handover has stopped meanwhile (a
deadline, say), its `/clear` is never entered. Chat stays locked while the `/clear` is in the
gate's hands, so what the gate records next is about it: after the Enter, a `/clear` withdrawn,
left on the input, or interrupted with nothing in flight stops the handover at once (rather than waiting to follow while the user might go on to another
session). If the Enter itself could not be written, the line is never left for a later press
of Enter: the gate takes it back off the same way (Ctrl+U, only while the input shows exactly
`/clear` at rest), and the handover stops saying so; if it cannot (the input shows other text,
say), the box and the handover's notice say that `/clear` is still on the CLI input. If the input
is found empty before any Ctrl+U, the Enter may have gone after all: the handover stops saying
that `/clear` may have run. Typing in the terminal while the handover's `/clear` is not yet
taken lets go of it, and the handover stops saying that the user typed in the terminal, not that
Claude Code refused it: before its Enter, that Switch did not enter it; while Switch was taking
it back off (Claude Code did not take it, or its Enter could not be written), that it may still
be on the CLI input; either way, that if the user's own Enter ran `/clear`, the session was
cleared without the handover. Only after its Enter does another notice in the box (a command of the user's refused
meanwhile) not stop it, since stopping once `/clear` ran would leave the session cleared without
the handover. A change of session before Switch writes its own `/clear` Enter is not a handover.
After that Enter the first verified destination is the only one that may receive the message.
The handover is sent only into the session that `/clear` started: one that had no
transcript when the tab followed it, or one read and found to hold no message of its own; a
session the user went on to meanwhile (`/resume`) that holds messages stops it, and one not read
yet is waited for. When an automatic in-place handover stops for
any other reason while its summary is still in memory (a deadline, an ended program, the
full-screen view, the tab not in front), Switch saves it if the session's transcript is still
as the summary saw it and names the file; otherwise the notice says the session changed and
nothing is kept. By default the handover
continues in place in that tab (below); only with a new tab chosen does the new chat open beside
the old tab. The new chat is linked, not forked: it carries the handover provenance
(`handoverFrom`, `parentSessionId`), so it shows as a continuation in the list and Threads, and
starts from the summary alone (a `--fork-session` would carry the full context). The old session
is marked handed over (`handedOverTo` in marks): its tab title says “· handed over” and its row
in Sessions starts with “Handed over”. Once a session has continued in place, a failed save of
these links (another window's lock or a damaged file) keeps them in memory: the save is tried
again up to three times, 5 seconds apart, and the next save carries them after that. A new tab
that fails to start removes only its own links; an earlier handover's mark on the old session
stays.

### Automatic handover: the agent chooses the moment

User-facing texts call a handover that continues the same work in a fresh session a
**Automatic handover** (the feature was once called rollover; the UI says "handover"); the code
keeps its handover names. **Settings → Handovers → Automatic handover moment** is **At the threshold**
(`compact.auto.trigger: "fixed"`) or **Chosen by the agent** (`"agent"`, the default since 2026-12-14; a config without the key, or with an unknown one, gets it). The fixed
mode is the rule above, unchanged. The decision for each sample is one pure function,
`rollover::decide` in the core; the fixed mode is its threshold rule and nothing else.

The agent mode works around the same threshold, as a band (`rollover::band`): the window opens
at 90 % of the threshold (360K for 400K); the threshold itself (100 %) is where an ended turn
rolls over with or without a marker, as before (otherwise a goal run would stall: the goal stops
nudging there); and the forced point for a turn that never ends is the lower of 110 % of the
threshold and the context window minus 40K, never below the threshold (with the 200K default,
95 % of the window, the band has no room and collapses onto the threshold). With Claude Code's own
point the window for that is the model's, as its compaction is off in these tabs. After two
handovers in half an hour the next one is asked about, so a running turn is not stopped for it.

Where the band has no room (in practice a 200K window: Opus up to 4.6, Sonnet 4.x, Haiku before
5.5, or a tab with `CLAUDE_CODE_DISABLE_1M_CONTEXT` or a small configured window) the agent mode
does not run (owner, 2026-12-01): that tab uses the fixed rule, with no ask, note, hints or forced
stop, and says so once per tab, also across a sleeping tab's wake ("Automatic handover: this model's context
is too small for the agent to choose the moment; this tab hands over at the fixed point"). It is decided per sample from the same window
computation the trigger uses, so a model change counts at the next sample; a tab launched with the
hooks that is now on a small window keeps them, silent (its hints are taken back). The setting's
line says the agent mode needs a 1M-context model.

The agent marks the moment by ending a turn with a line that says only `ROLLOVER: READY`. It is
read as the goal's status line is (`goal::signal`): only the last non-empty line of the turn's
final text, literal ASCII, in a top-level paragraph (not code, a quote, a list or a comment). A
marker under a goal status line that ends the work (met, blocked) is no marker. It counts only
from the latest ended turn of the main transcript, written past the point this process attached,
inside the window, once per session. The text above it is the agent's **handover note**, cut to
8,000 characters (at a line break where one is near) so the whole handover stays one inline
paste. A marker inside the window brings the handover forward; below the window it says nothing.

At the threshold without a marker, and only where the handover runs by itself (Automatic; Ask first opens the dialog at once as before), Switch asks the
agent once for its note: one message, sent like a goal's reminder (the composer's own send,
`echo_first`) once the session rests. For a new tab, sending also waits for open jobs.
The message asks for progress, remaining work, the next step, and each running job's purpose
and task or job ID. For MCP workers jobs the note says the next session can fetch the result
with the workers `result` tool by job ID. The message is staged and withdrawn as a reminder is, but reports to no
goal: its Enter is no reminder of the goal's and its prompt is not the user's message (so a
running goal is not paused, and a paused one does not take it back). It counts as asked once its
Enter went, as the staging says, never from what the box shows. A tab hidden meanwhile is looked
at for it, as for a goal. An ask that could not go within 2 minutes (Chat off, a draft in the
box, the window busy; a wait for background work does not count) lets the handover go on without
a note. The handover waits for the turn that message starts (or 10 minutes); that
turn's final text is the note, with the marker or without. With nothing to read in time it goes
on without a note. A new-tab handover keeps a usable note while background work finishes, even
if the agent marked an early break below the hard point. A later marked note replaces it.
Ordinary job reports leave the note in place, and Switch withdraws outstanding requests for it.
A note asked for or waited for is dropped when the context falls below the
window again (`/compact`, a larger window, a higher threshold) or the handover no longer runs by
itself (Ask first, the dialog), so the goal does not hold on it; an ask still waiting on Claude
Code's input for its echo is then taken back.

The note goes on top of the generated handover, under "The previous session's own handover note
(unverified)", and one closing line asks the new session to check the state first (git status,
re-reading the files the note names) and then continue with the note's next step. Without a note
the handover goes as it is, with no automatic continue. The start log says "automatic, with the
agent's handover note" for such a handover. An automatic start's line gives the numbers of the sample it was decided
on, not a later read; the dialog's line is written when Make is pressed, not when it opens.

A goal holds as soon as the turn's final text carries a marker the watcher will take (inside the
window, past the attach point, grown since an automatic handover), and while the
note is asked for or waited for ("waiting for the handover"): the goal looks every second and the
watcher every five, so otherwise the goal's reminder would go first.

Loop guard: after an automatic handover the new session's marker counts only once its context has grown by
20K since it was first seen (a large handover may start inside the window); after two automatic handovers
in a tab within 30 minutes, that tab asks first (the dialog) from then on. An automatic handover whose
summary was dropped and made again counts once. A new-tab successor carries the source tab's
`rollover::Chain` (or starts with rollover provenance when no source tab is open) and baselines from its
first verified sample; both the rollover trigger and the idle handover offer respect that growth guard.

**Hooks and the rule (agent mode only).** A model cannot see its token count, so Switch tells it.
A Claude tab started with compaction off while the agent mode is chosen gets, for its own process
only, `--settings` with Switch's hooks file (`rollover/hooks.json` beside config.json) and
`--append-system-prompt` with the rule for the selected destination (`rollover::rule`). For
this tab the agent may write the marker while jobs run. For a new tab it waits until its jobs
finish before writing the marker. Both rules reserve it for the main agent after the window
opens, outside an answer that asks the user a question or gives a goal status. The rule has
no numbers, so the cached prompt prefix stays; tabs started earlier keep what they had, so both
ways live side by side. The options go before a `--` that ends Switch's own (a handover's first
prompt). This is the only place where Switch gives Claude Code a hook: the fixed mode, the goal
and every other launch stay without one. The hooks file names two hooks in exec form (no shell),
both running `claude-switch.exe rollover-hook <post|stop> <state folder>`, which reads Claude
Code's JSON on stdin and prints one line or nothing, never an error. The watcher leaves hints as
one small file per session and kind in that folder, and the hook that acts on one takes it, so
each is said once:

- a line after the next tool call (PostToolUse `additionalContext`), once when the window opens
  and once at the threshold: "Claude Switch: context at 37%, rollover window open, hard limit
  44%." with the next step (numbers as shares of the context window); after an automatic handover the
  window's line waits until the new session has grown, as its marker does;
- the ask for the note while a turn runs past the threshold (Stop hook, `decision: block` with
  the same request as the message above, never when `stop_hook_active`): the turn then goes on
  to write the note and the marker, and its final text is the note even without the marker; the
  watcher takes the hint back when it asks through the send instead. The note is the answer
  recorded after Claude Code's "Stop hook feedback" in that turn; feedback after the turn's last
  record means the turn runs on, although the answer it blocked still reads as its end, until
  nothing more is written for 10 minutes (a turn that died there); once its note is taken the
  ask is free again, should the session go on;
- the force at the hard limit (PostToolUse `continue: false`): the turn stops after the tool
  that is running, never at a permission prompt, and a toast says so; the note is then asked
  for through the send as above (Claude Code runs no Stop hook after a hook's stop). Never while
  the note is asked for or written (that turn is the note), and a force no tool call took is
  taken back once the turn ended, so it does not stop the next turn (and is free again for a
  later turn past the limit, should the handover fail and the session go on).

The ask and the force are left only where the handover runs by itself (Automatic): with Ask first
the dialog opens, and an agent told to stop would have stopped for nothing; the line stays.

The hooks stay silent inside subagents (`agent_id` in the input) and for an input that names no
session ID. All hints of a session are removed once it rolls over or is asked about with the
dialog, when a tab with the hooks starts or resumes it, at its tab's first look at it and when
its tab closes; at the first launch of a run, claims a killed hook left and cut writes older than a
minute and hints no hook took for a day are removed (younger ones may be another window's).
Not checked: from which Claude Code version the exec form (`args`) is read; an older one would
run the bare program path (no version gate yet). Recorded with Claude Code 2.1.333 (2026-12-01, `claude -p` with Switch's own built
program): hooks from `--settings` run, in shell and exec form; `additionalContext` reaches the
model; the Stop hook's ask made the agent write its note and `ROLLOVER: READY`; PostToolUse's
`continue: false` stops the turn after the tool's result, recorded as an `attachment` of type
`hook_stopped_continuation` and nothing more. The transcript reader now takes that record as the
turn's end (as an API error's notice) and shows it as a hook stop; the agent mode counts such a
turn as ended. That hooks run inside subagents and carry `agent_id` is from Claude Code's hooks
documentation, not recorded.

Decided after the rollover-with-running-work review (2026-12-04). Whether the rollover continues
in place is one answer (`auto_handover::rollover_in_place`: the setting, and whether the tab can
continue in place) for the hook's line and ask, the composer's ask and its card; only the
standing rule given at launch cannot follow a later change. While a new process's ask waits for
open jobs, its card reads "Waiting for background work", not "Waiting for the agent’s handover
note"; while Switch only scans the transcript the card reads "Checking for background work", and
when the wait pauses with open work it names that work. A turn that runs meanwhile (a job's
report starts one) leaves the wait and its two-minute pause clock running instead of starting
them again. While work is open, the Stop hook's ask takes only an answer that ends with the
marker as the note; an unmarked one ("waiting for X") makes Switch ask again the usual way. A
kept note is dropped once a user prompt starts a turn after the note's own turn: hours of the
user's own work never end in a roll on an old note. Only a message the user typed counts, not a
slash command's record (Switch's own `/rename` included), and only a note the agent wrote: a
"no note" left by an ask that timed out is never dropped this way. The drop happens before the
sample is decided, so that sample asks for a note rather than rolling without one. While Switch
does not yet know whether work is open (still scanning), a hook answer without the marker waits
and the hook's ask is kept; an unreadable journal counts as open work. A composer ask waiting
for jobs keeps its first time, so its card's clock runs on and the ask's time limit ends it. The
back-off of rebuilds for job reports starts again once no job is left to report.

### Handover offer after a long idle

When a tab with a large context is used again after its prompt cache's TTL has expired, its first
request rewrites the whole context to the cache. **Settings → Handovers → Offer a handover after a
long idle** (`compact.idleOffer.enabled`, on by default) and **Idle handover from**
(`compact.idleOffer.tokens`, default 80K tokens, 40K–500K) offer a handover at that moment instead.

Claude and native chats share `rollover::idle_offer`, the texts, controls and dismissal by request
time. Only the sources of the facts and the action behind **Compact here** differ. Native tabs
use the bound endpoint's cache policy and always compact in the same session. The parent
request's dispatch time is an optional `request_ms` on its existing call-budget record. Titles,
reviews and child requests leave that clock alone. An older build stores none, also in a file that
has one, and a fork carries no budget. So a file is read with the later of the saved time and the
last retained answer's timestamp. A clock that moved backwards cannot expire the cache early.

**The undone message in a native chat.** When the undo job ends, the port sends one
`Update::Undone`: the message to give back, and the one the undo before it gave. A failed undo sends
none, and neither does a chat that opens with an undo staged, so a message returns once. From then
on it is an ordinary draft: the box's own, or a held `draft_undone_<message id>` beside a draft,
saved with the tab and carried by a model or account switch. The pane takes it out again only while
it is exactly as given. `Session::undone_prompt` decides who wrote a prompt, from the `own` mark and
the `message-box` note set when it was sent (a handover, or a custom command's typed line). Older
messages count by their id. An undo that goes on to an earlier prompt adds its file changes to the staged
plan with copies of their own, and Redo puts each file back in one step to what it held before the first
of them. The plan holds the last undo first, as builds before this change redo files in the order of the
plan. A file that Redo put back leaves the plan at once, so the pane reads the plan again when a Redo fails.

The native opening worker reads the conversation up to a staged undo, after final cuts and forks.
It stops at the newest measured answer or summary. An estimate counts what a request would carry,
so nothing from before a summary but the projection's recent messages. After a takeover or Redo a
worker reads the size again, and it is unknown until then. A read-only tab gets no warning.
The optional `native.context` operation note on the answer carries the agent meter's result. Raw
usage remains the billing total, which can cover multiple calls. The pane displays restored sizes without arming automatic compaction.
Live automatic compaction keeps its existing idle timer. The warning uses the persisted clock.

For Claude tabs, `ChatInfo` records the newest
assistant usage record's timestamp (`usage_ms`) and the prompt cache TTL reported by the transcript
(`promptCacheRequested` `"1h"` / `"5m"`, or `usage.cache_creation.ephemeral_{1h,5m}_input_tokens`),
replacing both on each newest accepted usage record (clearing absent fields instead of inheriting stale
values from an earlier record) and defaulting to 1 hour (`rollover::CACHE_TTL_1H`) for subscription
accounts' main conversations when a record reports neither. Post-compaction context (`effective_context`)
is used when compacted.
For terminal tabs whose Session view is hidden (`pane.model.chat` not polled), `auto_handover_tick`
reads the shown tab's verified transcript tail off the UI thread when its file stamp changes.

When the shown live tab is at rest (ended turn, nothing queued or staged, no handover in flight,
not held by `rollover::Chain`), its context is at or above the threshold, and the elapsed time
since `usage_ms` is at least the TTL, Switch shows a non-modal InfoBar at the top of the tab
(in both Chat and terminal views): e.g. "This tab has been idle for 3 h and holds 240K tokens: the
next message rewrites all of it to the cache. Hand over to a fresh session instead?" with **Hand
over** and **Continue here**. Where the tab continues in the same session, the bar offers to compact
it in place instead (`rollover::idle_compact_offer_text`). In Chat, pressing Send for an ordinary message (not a slash command
or shell command) while the offer is active holds the draft in the box so the user can choose
before paying the rewrite.

- **Hand over** starts Switch's existing in-place handover (or a new tab if **Where it continues**
  is A new tab) with the summary built from the transcript alone (or an already-recorded note).
  It never asks the cold session for a note: that request would itself pay the full cache rewrite.
- **Continue here** dismisses the offer for that `(session, usage_ms)` idle period; a newer request
  that later goes idle past the TTL re-arms it.

### Continuing in place

A handover continues in the tab and CLI process that run the session, by default: from the
dialog (whose **Continue** then reads **Continue here**), automatically, and from
`compact --open` or `/switch-compact` through the pipe. It needs a tab of the running window
whose identity is verified as that session, with a live process and the Chat view's pane (and,
for the dialog and automatic handovers, as the chosen account). Otherwise, when **Where it
continues** is A new tab, or when Switch is not running, it opens a new tab as before.

Switch turns the Chat view on in that tab (that tab only; the saved Chat default for new tabs is
left as it was) without bringing it to the front, and goes through the Chat view's gate for every
write; it never writes to the terminal itself. The handover runs in its tab wherever that tab
is, as a JSON tab's does and as a goal's reminder is sent: the tab the user is working in stays
in front (owner, 2026-12-03: a handover moved the user from the tab they were working in; until
then the tab of a starting handover was brought to the front, and a job whose `/clear` had run
waited for it to be shown). A tab behind with a handover is read and its gate driven by the chat
tick's pass over the tabs behind (`has_chat_work`), and before `/clear` its step waits until the
transcript as it is on disk has been read, so the check below never looks at old records. Right before `/clear` it checks that the handover still
covers the session: the transcript's length is recorded when it is read for the handover (the
dialog's, the automatic one's and `compact --open`'s, which passes it in its request), and a
prompt recorded at or past that offset means the user sent something since, so it stops with that
reason before clearing. It also waits while the composer holds a draft or a picture, or anything
is queued or staging, and never clears under them; if they stay past the deadline it stops, the
session uncleared. A refusal the gate checks again by itself (a menu, new output) is waited for;
any other notice in the box (an earlier handover's, a command taken back) is not, since nothing
would clear it. If the gate's own re-read of the session right before writing cannot be made, the
step tries again a second later, and a check that never passes stops at the deadline saying the
session could not be verified. At an idle prompt it then sends `/clear` with the gate's slash command path (up
to 90 seconds for the prompt to become idle), waits until the tab has followed
the CLI to the new session that `/clear` starts (the same following as for any `/clear`; the
running records are read every second meanwhile, up to 30 seconds; the new session counts as
followed once the pane is pinned to it, even if the CLI has yet to write its transcript),
then puts the handover in the empty composer and sends it with the
composer's own send as that new chat's first message, so its checks, refusals and staging apply:
a handover of several lines is entered by the gate once the input line shows it, and a staging
the gate gives up on stops the handover with the draft left for the gate's recovery (up to 60
seconds). A draft, even just spaces, is never replaced. The first paste waits while the drawer
has the keyboard or a subagent's conversation is shown. The handover counts as sent only once the
gate has written the Enter of that very message: a box that is merely empty again (the queued
send cancelled, its text removed) marks nothing as handed over and deletes nothing: a send that was cancelled stops the handover at once, saying so. A handover still queued when its job stops leaves the queue and stays in
the box. If the paste went and only its Enter could not be written, the job stays with it: the
box keeps the text and offers Press Enter, that Enter counts as the job's own (the handover is
then done and linked), no deadline runs while the user is asked, and nothing is pasted twice. Line breaks in the first message are LF (CRLF from an edited or saved handover would
pass the prompt's check and be refused by the gate's paste after `/clear`).

Time during which Switch cannot act does not count against a step's deadline: while the window
takes no writes (minimized, a dialog or menu over it), in every step; once `/clear` has run,
while the user has switched the tab to its terminal (every write goes through Chat) or put the
keyboard in the terminal drawer of the tab in front; and while the first message's Enter could
not be written and the box offering Press Enter is in a tab not in front
(`handover_in_place::Held`). The handover then goes on once that is over, rather than
leaving the session cleared without it. Before `/clear` a tab showing its terminal still stops
at the deadline (the session is untouched), and the notice says so. A tab merely behind another
holds nothing. An ended program stops the job at once in every case. Since the user may not see
a tab behind, a job that stops before `/clear` names what it waited for: a subagent's
conversation left open in the tab, the tab's records not read as they are on disk, a draft or a
send in its box, Chat switched off, the drawer, or (otherwise) a prompt that never became idle.
Its notice names the session ("The handover of … did not continue in its tab") unless the tab is
in front, and a handover finished in a tab behind says "… continues from the summary in its tab".

A job held this way after `/clear` for more than five seconds says so until it goes on: a
"Handover waiting" bar that names the saved file and what lets it go on (the window not
minimized and with no dialog or menu open; the tab shown in the Chat view; the message box
clicked; Press Enter in its box), a mark on its tab saying the same, and a tray notice (a click
shows the tab). If the reason changes while the notice is up, the bar and the mark say the new
one at once; the tray says each reason once while the notice is up. The bar is one for the
window: when the job it speaks of goes on while another is still held, it speaks of that one, and
it goes only once none is held (review of C3, 2026-12-03). Only the tab in the terminal
view and Press Enter ask for the tab to be shown, since only there does showing it help.

**Decided (review C3, 2026-12-03): handovers in several tabs run side by side.** Until then a
handover that started while another was in progress in another tab waited for it to end. That
queue existed only so that no handover took the front from another (each was brought to the
front then). Since none takes the front, it only made one tab's job wait on another's: a job held
without limit (the tab in the terminal view, the drawer, Press Enter) held every other tab's, and
a queued automatic handover froze its tab (its session marked done, its goal waiting for the
handover, its context growing with compaction off). Nothing else is shared between two jobs:
each writes only to its own tab through that tab's gate, keeps its own deadline, notice reason
and automatic Read, and the automatic summaries are made one at a time by the watcher anyway. So
each job starts in its own tab at once, and its clock starts then. A second handover of the same
session is refused instead (below).

A handover of a session is refused while one of it is continuing in place in a tab (from its
start until its first message was taken or it stopped), or while an automatic one is being made
for it that still covers it, or while the first message of one that stopped after its `/clear` waits in a tab's
message box for one Send (`Offer`): from the dialog (it does not open; Make and Continue here
are refused if one started since), from `compact --open` and `/switch-compact` through the pipe,
and by the automatic watcher, each saying why; for an offer, the notice names the tab and says
to send or clear the waiting message first (it has no time limit, so nothing waits silently),
and the refusal ends once the box is cleared or the offer is withdrawn. An offer sent after its
session was marked handed over elsewhere since it was made goes as an ordinary message and
leaves that continuation as it is. Two would give the session two continuations: the old tab still gets
its `/clear` and its own summary, and the second's link overwrites the first's (review C2,
2026-12-03). An automatic summary the session has moved past since its sample (a skill run in that
session that asks for a handover writes to it first) would be dropped when it finishes: it holds
back no handover asked for from the dialog or through the pipe, which cancels it and goes on
(review round 2, H1; refusing would drop both paid summaries and pay a third). The automatic
watcher looks for a handover continuing or offered before it pays for a summary, and waits while
there is one (H2). Closing a tab or the window with a
handover still continuing there says what becomes of it. The saved file stays and is named;
a paid automatic summary is kept on close if it still covers its source. A crash after the file
is saved leaves its unopened mark for the next start. Up to 100,000 UTF-16 units the handover goes
whole, pasted on the input: Claude Code shows a paste as its marker (script `long-paste` of
`recorder compat` checks one of 15,000 within the gate's echo wait, which grows by a second per
10,000 units up to 20 seconds for a long paste). Until 2026-12-01 the limit was a new tab's
15,000; above it the session read the saved file, and since the running session has no rule for
that file the new session often sat on Claude Code's Read question (owner's report: up to 101
minutes). Above 100,000 the first message still asks the session to read the saved file. The
running session has no rule for that file, which lies outside the project folder. If Claude Code
asks during the verified first turn, Switch uses Chat's permission reader to approve just that
Read, once. The new transcript can start with the CLI's own local `/clear` command record; that
is not the first model message, and it is the only record the checks skip (a `/effort` before the
handover means it would not be the first message). Ultracode stays as it was over `/clear` (see
"Ultracode"). For file-based in-place handovers the new pane reads up to 2 MiB
on its first open so API-request records do not push the first prompt out of the normal tail;
later reopens use the normal 256 KiB. Approval requires the full permission prompt and exact
absolute drive path (Windows slash, verbatim prefix and ordinal case
differences aside). The transcript must show a lone pending Read
whose `file_path` is that exact file, with no subagent that could be asking. If the transcript has
not caught up yet, Switch waits; it never approves from the screen alone. For a path split over
rows, Switch removes one margin cell from each continuation and ignores terminal padding. It does
not infer spaces, require full rows, or use terminal wrap flags, which can survive a redraw.
The recorded **Read file** prompt has a solid divider above its title. A reconstructed test also
covers an unrecorded variant without that divider: it requires the exact title directly above
the opening dashed rule, a matching closing rule, the exact question, Yes/No choices and footer.
Switch never adds an allow rule or agrees to keep allowing outside reads. Before Enter it rechecks
the screen, the turn and the pending call. A card answer, Escape or a terminal key cancels
automatic approval, and Switch never writes over a card answer in flight. A different or unreadable request
is left to the user. The automatic Read waits at most two minutes (time in which the window
takes no writes not counted) and reports why it gave up
to the Windows debugger, naming only the saved file's basename. It is armed by the gate's Enter
of the job's own first message, compared in full (the gate's own report of what it entered is
cut to 400 characters, which a file request for a long path exceeds). As soon as the tab has followed Claude Code to the new session (its id is
known, before the first message), the new session gets the handover provenance and continuation
name, the old one is marked handed over, and marks.json is saved; the `/rename <continuation
name>` is queued then too. So a crash between `/clear` and the first message, or before the
message is confirmed, keeps the chain. The `/rename` waits for the new session's first turn to close, then
for an idle prompt, and goes through the same slash gate (which re-checks the session right before
writing), so Claude Code's own name follows as for a tab rename. A pending `/rename` is saved with
the tab in `terminal-tabs.json` (`rename`) once the tab is saved as that session, and a reopened
tab queues it again; it is never sent before the gate allows it. A step that does not happen in
time, a process that ends, a tab that changes session before `/clear`, or a Claude Code that draws
its full-screen view (where Chat cannot send) stops it with the reason; the early links are then
taken back (the old session's earlier handed-over mark is restored) and the queued `/rename`
dropped. Only the link fields the job installed are rolled back; a new pin, edited name or
other mark on the continuation is kept. Nothing else is sent, and the notice
names the saved handover file, which is kept either way (an automatic summary still in memory is saved then, while the session is unchanged; see above).

Once `/clear` has been entered, an empty session is no use (owner, 2026-12-01). Following the new
session and sending the first message each get their time once more before the job stops, and a
moment in which the tab's live record cannot be read (the pane still pins the new session, only
unverified) holds the first message rather than stopping the job; an Enter already written for it
in that session ends the job as handed over. A job that still stops after `/clear` ran, or may
have (its Enter was written and the gate then took the line back, or terminal input came in
between), keeps its first message for the message box of the new, empty session `/clear`
started: put there at once when the tab shows that session and the box is free or already holds
exactly it (the gate keeps the draft of a send it could not finish), otherwise once the tab
shows it, for up to five minutes; the notice says which. It is never sent by itself. Sent by the
user as it is, entered by the gate in that session, it finishes as the handover: linked and
named, the pin moved, the goal carried, the original deleted if that was asked for, as long as
the original is still as it was when the offer was made. The offer has no time limit while its
text stays in the box, so the original may have been resumed and worked on elsewhere meanwhile:
the text then went as an ordinary message, and the original is neither marked handed over nor
deleted and keeps its pin and goal, with a notice saying so. The user's
own edit of it, or another session, makes it an ordinary draft. The early links were taken back
when the job stopped and are made again only then.

"Delete the original afterwards" needs the tab to show, verified, that it runs the new session.
Claude Code may write the new transcript only after the first message, so a tab that does not
show it at the Enter keeps the request and the original is deleted once it does (and is still as
it was when the handover finished); the original is kept, with the reason, when the tab ends,
closes or goes on to another session first, or after ten minutes.

## A goal kept by Switch

A softer stand-in for Claude Code's own `/goal` (2.1.332), which the owner found too insistent
("agents can't stop it at all"): that goal is enforced by a built-in Stop hook that sends Claude
back after every turn, fires in `/btw` side chats too, and is cleared when Switch hands a session
over (a new session; reason `resume_swap`). Switch keeps its own goal instead (decided
2026-11-29). It never types `/goal`, sets no hook and writes nothing outside its own state; the
only thing Claude Code sees is an ordinary message. The rules are in `crates/core/src/goal.rs`
(no window, no files), the window's side in `view/chat/goal.rs`. A native tab's goal is another thing,
checked by a reviewer of its own: see [Native agent](NATIVE-AGENT.md).

**What it is.** One line of text (white space folded, control characters dropped, at most 400
characters) for one session. It is set from the tab's menu (**Set goal…**), from the message
box's right-click menu, or edited from its chip; no keyboard shortcut. A blank text clears it.
Setting or editing starts it running with the counter at nought. It needs a session the tab is
verified to run (or the new chat the tab followed Claude Code to, before its first message).

**The reminder.** When a turn of the main session has ended, Switch sends one line through the
composer's own send, so the gate's every check applies and Switch never writes to the terminal
itself:

    Continue toward the goal: <goal>. When the goal is met, you are blocked or need me, or you
    are only waiting for background work or someone else, end this reply, and only this
    reply, with exactly one status line, alone and as the very last line: GOAL STATUS: MET, or GOAL STATUS: BLOCKED - <why>, or
    GOAL STATUS: WAITING - <what for>. Without that line, or with anything after it, Claude
    Switch reminds you again. Do not write the line in any other reply.

It is ASCII on purpose (a plain `-` before the reason), since the gate waits for its echo on the
CLI's input. Reminders in the wordings Switch used before (which asked for a line starting with
GOAL MET, GOAL BLOCKED or GOAL WAITING) are still recognized as Switch's own, never the user's.

**When the goal is over.** The reminders stay in the conversation, so Claude would go on ending
its replies with the status line. When a goal that was reminded at least once ends (Claude said
MET, or the user chose Clear goal), Switch tells Claude once, with the user's next message: that message is sent with `[Claude Switch: the goal is over. Do not end
your replies with a GOAL STATUS line any more.]` and a blank line in front of it (`goal::OVER_NOTICE`;
`Tab::goal_over` remembers the session). A goal the user cleared is also told at once: the notice
goes alone, as a message of its own with `OVER_BODY`, once the session rests and the same checks as
a reminder hold, at most three times, 30 s apart (owner, 2026-12-01: Claude kept replying WAITING,
BLOCKED and MET after Clear goal). A met goal is not: it waits for the user's next message, as
Claude ended it itself. While no message goes and none is sent alone, nothing is sent. A message that
starts with `/`, a shell line, a message with attachments only and the goal's own reminders do
not carry it and leave it pending. The notice comes before any attached file paths. It counts
as told when Enter succeeds; a paste interrupted before Enter does not use it up. A
goal set or taken up again forgets a notice not yet sent. Pause, the limit, BLOCKED and a
WAITING sleep are not the end: the goal may go on, and no notice goes. A goal cleared before any
reminder went has nothing to take back unless the session learned the protocol from its
handover or an earlier reminder before a pause or edit. A status line after the end changes nothing:
only an active goal reads one. Not kept across a restart of Switch. A cleared goal (not a met one,
which Claude ended itself) also tells Claude alone once the session rests, since the turns Claude
starts by itself never carry the notice (owner, 2026-12-01): at most three tries, 30 seconds apart,
held by everything that holds a reminder (a draft, a card, open work, a handover being written or
due, the rollover) and staged as Switch's own paste, like a reminder: Enter only on its echo, a
failed echo taken back off the input with Ctrl+U, a goal set meanwhile cancels it, and the window's
pauses do not hold its deadline. A notice that cannot go alone (a met goal's, tries used up, the
tab now runs another session) waits for the user's next message without keeping the tab polled or
awake (review F10, F30 to F32, 2026-12-01). The
notice is not the user's text: the transcript reader, the history list, search and handovers
take it off the front of a prompt (`goal::without_over_notice`), so the bubble, copies, recall
and the queued-message match show and use only what was written.

"Ended" is read from the transcript (the newest record is an `end_turn` with no call pending)
and "may send" from the gate ("What counts as ready": the screen's idle, quiet input, no card,
menu or permission prompt). After the first reminder the next one needs more than an idle
screen: the reminder Switch sent must be on record (a prompt that reads the same, spacing aside,
at or past where the transcript ended when it went) and the turn's end must come after it. A
command's output or an old turn end alone therefore cannot release another reminder. Task
notifications and peer messages that start turns are tracked separately from prompts the user
typed: their completion cannot stand in for an interrupted reminder's turn end. So are the other
turns nobody typed: a wake-up Claude scheduled (ScheduleWakeup, a scheduled task), Claude Code's
own continuation (a usage limit that reset, a sleep, a restart) and a host's or its own notice.
Claude Code 2.1.332 marks a turn's first record with `turnOrigin` (and the summary of a
compaction made inside the turn, which is left out), and its bundle names
`scheduled`, `task_notification`, `auto_continuation`, `peer`, `host_synthetic` and `system` as
the origins that are not the user's; most of these records are Claude Code's own (`isMeta`) and
show nothing in the conversation. Each is a turn boundary like a delivery, so the turn it starts
is never read as the answer to the reminder before it, it wakes a waiting goal, and its end lets
the next reminder go. One that is recorded as a plain message (seen from the desktop app only)
still reads as a message of the user's (see "A message of the user's" below). A goal remembers
its verified reminder end while a draft or another gate holds it. If the end fell out of recent
history before it could be verified, the reminder is sent again rather than assuming it was
interrupted, never within a minute (`RECORD_WAIT`) of the last one sent (release review,
2026-12-09: a long burst of records could otherwise send several in seconds). A goal set at an idle prompt reminds at once; set while a turn
runs, after that turn; in a new chat with nothing in it, the reminder is the first message.

**What holds a reminder back** (the goal's line says which): a dialog over the window or a
minimized window; a handover of the session being written, waiting for review or continuing in
the tab; the handover's `/rename` still to go; the tab showing the terminal instead of Chat; a
question, permission or menu card, or an answer on its way; a draft, attachment or shell mode in
the message box (the box is never filled over a draft, and nothing is typed beside it); a held
or staged send, a command in flight or messages waiting in Claude Code's queue; keys typed in
the terminal within the last three seconds; a subagent's conversation open in the view (the box
then sends to that agent and the model holds its records: nothing is read or sent until ‹ Back);
and anything else that keeps the input from reading idle.

**The first message goes at the first turn end** (owner, 2026-12-02: a goal set while a turn ran
showed "waiting for background tasks to report" for good, and the agent was never told the goal).
The goal's first reminder, which tells the session the goal and the status line, goes once at the
first turn end after the goal was set (or edited before it went), even while background work runs:
shells, subagents, MCP tasks, workflows and background agents, and the handover watcher's process
check, hold it neither in the goal's rules (`Goal::first_due`) nor in the send (`goal_send`) nor
while its echo is awaited (the staged paste's `first`). Everything else still holds it: a turn on
the screen (it is never typed into a turn), a card, a draft, a send of Chat's on its way, keys in
the terminal, a subagent's conversation open, the window's first reading of a long transcript, and
a shell or agent view that appears between the paste and its echo (a new turn's work), and, as
for every reminder, records not yet read as they are on disk (a turn a background report started
since the goal's step looked shows there before the screen does; review C4, 2026-12-03). It is
counted when Enter went on its echo, or in a JSON tab when the message was written, and never goes
twice: `Goal::sent` ends it, a withdrawn paste (a delivery won the input) leaves it due, a failed
one pauses the goal. Only the reminders after it wait for background work as below (and the nudge
about that work goes the same way: `Goal::jobs_exempt`). A goal read
back after a restart, or carried by a handover whose document named it, has been told already; an
edit keeps what the goal before it had (an edited goal whose first message went waits for the work).

**Background work.** After a turn ends, a running background shell holds the reminder: one the
tab's own process launched (from where it first attached to the session on: its launch, a first
verified read, or a `/clear` or `/resume` that found it; a `/resume` away and back keeps the first). A shell a process that is
gone started never gets an end record and holds nothing, nor keeps the tab awake (review F17). Long
background work never pauses the goal (owner, 2026-12-03: pausing on long background work defeated
the purpose of a goal; until then a shell, subagent or task that ran ten minutes paused it until
Resume). See **The nudge about background work** below. A background shell is a
`Bash` or `PowerShell` command that asked to run there, and also one Claude Code moved there
while it ran: a build whose time ran out, a command set aside so a message could reach Claude,
one the user sent there with Ctrl+B (a long build or test run most often gets there the first
way, and Claude then ends its turn to wait for it). A structured task ID counts even without
an output path; a path printed for another ID is never adopted. An agent's interim report that
it is waiting on its own background work does not release the reminder. A subagent still listed as
running after the wait gets the same nudge: its permission prompt shows as a card, which holds
every reminder, and an agent's view or list drawn between paste and Enter withdraws it. Switch
also holds reminders while an MCP background task of the goal's is open. The result of a
recorded MCP call names the task it moved to the background, and a notification with that task
ID and a terminal status closes it (a confirmed stop also closes it). A task is the goal's when its
call is recorded at or past the goal's MCP point. A new goal takes that point from where the
current Claude Code process attached to the session (the transcript's length when the tab first
verified it, where a `/clear` or `/resume` in the same process found it, 0 for a new chat); when
that is not known yet, from the start of a turn still running, else the transcript's end. So a
task started by the turn running when the goal is set or edited, or by an earlier turn of this
process, holds it, while one a process that is gone started (before a `/resume`) never does,
however long it stays open without a notification. In a handover's new session the point is 0.
It moves forward only on Resume of a goal read back after a restart (to where the current
process attached, else the transcript's end). Resume and edit never exempt a task from the
check. The safety check before paste and Enter uses the handover watcher, which can see work
started before the chat reader's bounded history and work carried across `/clear`. An
unreadable or unfinished record is not an all-clear. A wake from WAITING moves where answers are read from, not this point. The
offsets are the main session's file only: with a subagent's conversation open, a goal is set or
resumed only when that file can be measured (the model then holds the agent's records). A
handover in place carries the goal only once the tab has followed the new session, and following
replaces the chat model. The process watcher keeps work still open in the old session.
A task is known by its ID and start, so a task with a known ID and another start is another task.
If a notification starts a turn, Switch waits for that turn to end before it sends.

Workflows and background agents hold a reminder the same way, by the same rules as an MCP task
(its point, the wait and the nudge).
The transcript records the launch in the call's result (`toolUseResult.status:
"async_launched"`, with `taskId` and `taskType: "local_workflow"` for a workflow, `agentId` for
an agent, also one Ctrl+B moved to the background), and the task is open until a
`<task-notification>` names its task id, whether it starts a turn or is handed into a running
one, or a TaskStop's result does (`task_id`, `task_type`). In the owner's transcripts of
2.1.330 to 2.1.332 every workflow was closed by one of the two, and 478 of 491 background agents
by a notification; the rest were cut off with their session. For an agent the terminal's list
and the agent's own files are asked first: one the list shows running is held as a running
subagent (above, with its pause), one that ended is over, and only an agent neither says
anything about is held from the transcript. The terminal's list does not show a workflow, and
cannot always be read. While an ordinary reminder is held for background tasks, its line says
“waiting for background tasks to report · reminder at 05:20” (for shells and subagents “waiting for
background work to report”), with the local time the next nudge is due. (The code and this text call
these messages nudges; the window's words are "reminder" everywhere.) A notice that an agent is waiting on its own work is
not its completion, even if the envelope says `completed`. Monitors and scheduled wake-ups hold
neither ordinary reminders nor handovers. A monitor may never end. A reminder answered
WAITING follows the timed-check rule below.

**The nudge about background work** (owner, 2026-12-03: pausing on long background work defeated
the purpose of a goal; "work out a good middle ground if 10 minutes is too short"). While
background work of any kind holds the reminder after a turn ended (an MCP task, workflow or
background agent of the goal's, a background shell, a subagent the terminal lists as running, the
handover watcher's process check), the goal holds silently. Once it has held for
`BACKGROUND_NUDGE_FIRST` (20 minutes: long builds and worker reviews commonly take 10 to 20) one
nudge goes through the normal gate: never into a running turn, over a card or question, beside a
draft, or past anything else `goal_hold` and the gate hold. Like the first message it is not held
by the background work itself (`Goal::jobs_exempt`: `goal_send` and the staged paste's
`wait_for_jobs`), but a shell first seen, a turn, an agent's view or list drawn between paste and
Enter still withdraws it. It names what still runs, as far as known, in the reminders' style, for
example “[Claude Switch: the goal has waited 20 minutes for background work: background task
k-7f3a has not reported, a background shell is still running. Check on it, go on with other work
toward the goal, or end with GOAL STATUS: WAITING - <what for> if you can only wait.]” (at most
three task IDs, then “and N more”; a subagent “is still running”; the watcher's check alone is
“background work”). It is one line, recognized as Switch's own (`is_nudge`), and its turn speaks
for the goal as a reminder's does (its exact words are kept, as for the timed check).

Each further nudge while the same work still runs waits twice the gap before it, counted from
the end of the nudge's own turn: 20, 40, 80, then 120 minutes (`BACKGROUND_NUDGE_MAX`) between
nudges. The back-off and the clock start over when the work changes (a task reports or a new one
starts, a shell or subagent starts or ends; a second shell beside a running one is not told apart)
or a turn other than the nudge's own runs in between (a delivery, a message: Claude did
something), so a fresh long job gets its first nudge at 20 minutes again; also on Resume, an edit
keeps it. The clock does not run while the window's own first reading of a long transcript is all
that holds (review F34). A nudge counts toward the limit in a row and the limit in all as a
reminder does, so `Paused::Limit` and `Paused::Total` still cap the run; a nudge answered WAITING
leaves the streak alone. A WAITING answer while the work still runs never goes silent for good
(owner, 2026-12-03): the timed check waits for the work as below, and the schedule goes on,
continuing the back-off (after a nudge answered WAITING the next comes after twice the gap, not
after 20 minutes again; after an ordinary reminder answered so, the first comes after 20). The
nudge goes through the same gate as the timed check and makes the goal run again. If the work
reports first (its notification usually wakes the goal), the ordinary rules apply: the timed check
after the WAITING answer, or the ordinary reminder. If the work reports before a nudge went, the
ordinary reminder goes instead. Settings › Claude tabs › Chat › Remind a waiting goal after only switches these
nudges off: with **Off** (owner, 2026-12-03: no nudges) the goal holds silently while the work
runs, never paused, its line “waiting for background work to report · reminders off”; turned on
again, the wait already run counts. A nudge staged when Off is chosen gets no Enter. The pauses this
replaced (`Paused::Agents`, `Paused::Mcp`) were never kept on disk (a goal read back is paused
as restored), so no goal can come back in either.

**How it is typed.** Nobody watches a reminder go, so it is staged like a send into a running
turn: the line is pasted into an empty, quiet input, and Enter goes only on a fresh echo of that
line or Claude Code's stand-alone single-line paste marker (five seconds at most). Neither a
permission prompt nor a new turn gets the Enter. A shell first seen between paste and echo
also interrupts it; so does any running shell for an ordinary reminder (it refuses the send; only
the first message and the nudge about background work may reach Enter beside the shells that ran
when they were pasted). Records not read yet are no
interruption: the Enter waits (within the five seconds) until they are read, and what they say
decides (a bookkeeping record written meanwhile no longer pauses the goal; review F33). The box is locked only while the send is staged.
If nothing was typed, Switch drops the draft and tries again later. The staging records what
became of the paste (entered, withdrawn after a delivery, or not entered) where it ends, and the
goal counts a reminder only when Enter went on its echo, never from what the box shows: an echo
cut short by terminal input whose notice has already cleared still pauses the goal instead of
being counted. If the paste or echo fails,
Switch clears the box and withdraws its paste with Ctrl+U when the same session's input is
visible, at rest and still shows the exact reminder or the same marker seen during echo.
A failed paste write is withdrawn by exact text only. If a delivery interrupted the echo and
the input clears, the goal stays active and the unsent reminder does not count; the usual gate
decides when it can try again. A reminder taken back off a clear input (a card, an agent's view or
new work came between paste and Enter) goes again after 15 seconds; after five in a row with none
entered the goal pauses (`WITHDRAWN_WAIT`, `WITHDRAWN_MAX`). Other send failures or an input it could not safely clear pause
the goal with a notice.

The offsets the goal keeps (where it was set, edited or resumed, where the last reminder went)
belong to one reading of the transcript, its generation. When the transcript is read again from
scratch (a new generation, after the file was rewritten), they mean nothing: the goal then counts
from the new end as if resumed there, the last reminder is treated as gone, so its turn gives no
status and the reminder is sent again, and a WAITING goal wakes on anything recorded after that
end.

If there's no eligible turn end on record, before or after the first reminder, Switch shows a
hold note while the CLI input is visibly at rest and nothing of Chat's is on its way. An Esc in
the terminal that cut the turn off (Claude Code's `[Request interrupted by user]`, recorded after
the reminder or the user's last Enter) is the user taking over: the goal pauses as Pause does
(`Paused::User`), at once, and nothing is sent again (release review, 2026-12-09). A reminder
lost without one (a swallowed Enter) is sent again after a minute of that idle state, not while a
turn is visibly running. One case sends again instead: Claude Code took the reminder as a queued
message (a `queued_command` record) into a turn something else started, such as a task
notification's, and that turn has ended. The reminder then started no turn of its own, so after
the same minute it is sent once more; that turn gives no status, since the reminder did not start
it. This happens once in a row: absorbed again before a reminder's own turn is seen, the goal
pauses as before. A carried goal also pauses if its first prompt never arrives at an idle
input. A goal on a terminal whose Claude Code process exited pauses.

**How it stops by itself.** Each is a state of its own, shown on the chip:

- **A status line** as the very last non-empty line of the last text Claude wrote in the turn
  that ended (not what it wrote before more work: a status line in the middle of a turn that went
  on says nothing). Whose turn it is decides first, simply and strictly: outside a handover's
  first turn, a status counts only from a turn whose own starting prompt is this goal's reminder
  for its current text, recorded at or after the goal's start (where it was set, edited or
  resumed), and only once Switch itself entered such a reminder since then. Two starting
  prompts with the same words after one Enter mean somebody else took over. If the real
  reminder was lost, an identical hand-typed replacement has no distinguishing mark.
  A turn the user, a task notification, a peer message, a reminder for an older
  wording or anything else started never gives a status, whatever it ends with; its end only lets
  the next reminder go. So an edit while a reminder is held, a new goal after a met one, or an
  edit racing an old reminder's record cannot be met by words about what was asked before. The
  core applies the same rule to what the window reads. And the status line must be that turn's
  final record: a tool call, a thought, another answer or any later record of the turn after the
  text means the turn has no status: a Stop hook's feedback (a blocking hook sent Claude back),
  an Esc, a prompt or delivery, any notice but those below. What may follow without taking the
  status away: a slash command typed at rest and its output, a session recap, a loaded memory
  file, and a hook's error or `systemMessage` that did not send Claude back (a Stop hook whose
  only fault is a non-blocking error must not keep a goal from ever being met). This holds for the
  reminder's turn, the handover's first turn and a reminder's turn read past a delivery alike.
  Claude Code 2.1.332 records `/model` and `/effort` typed at rest as a prompt of their own, so
  the newest prompt is then the command and not the reminder. The reminder's turn is still the one
  read, up to its own end, when that end is on record before the first such command, no prompt
  of any kind sits inside the turn, no delivery came after the reminder, and nothing follows the
  end but such commands, their output and the records above. A command that started a turn of
  its own (its answer follows it) gives no status. A command typed while the reminder's turn
  still ran (a `/model` in a long turn) runs in the CLI by itself and prints: its record and
  output sit inside the turn, which goes on to its own end. The turn read is then still the
  reminder's, up to that end, when every prompt inside it is such a command with its output
  right after its record, no delivery came after the reminder, and nothing follows the end but
  commands typed at rest and the records above. A
  command inside the turn with no output on record, or a message typed into it, still means no
  status. A Stop hook's stop is found the same way when only such commands follow it.
  And a status is taken only once the CLI's screen has rested, with no turn, card, output or
  keys, for two seconds, from the records read at that moment: a blocking Stop hook may run for a
  while after the turn's last record before it writes anything. Until then the goal sends
  nothing and its line says what keeps the screen from settling (a bell, a session that could not
  be verified, a full-screen view, a send on its way, a turn still showing as running). If it has
  not settled after a minute, the status is taken all the same, from the records read then, rather
  than waiting for ever (owner, 2026-12-08). MET waits five minutes (`MET_SETTLE_WAIT`): a Stop
  hook running a test suite may still send Claude back, and a met goal is forgotten. The status
  is read afresh at each look, so it is taken only if it still stands then (release review,
  2026-12-09). A tab
  that shows the terminal instead of Chat lets a turn end's bell go as Chat does (when the input
  is idle, or with the next record), so its goal can still settle. A turn read past a delivery
  needs no rest: the delivery's own turn shows the reminder's turn, hooks included, was over.

  Known limit: an asynchronous Stop hook (`async: true`, which can wake Claude again by exiting
  with code 2) runs after the turn has ended, and nothing of it shows in the transcript or on
  the screen until it wakes Claude. A status taken meanwhile stands; the woken turn is one
  Switch did not start, so it gives no status of its own.

  A Stop hook that stopped Claude (`continue: false`, recorded as the Stop hooks' summary with
  `preventedContinuation`; Claude Code 2.1.332 writes that summary and then ends the turn) ended
  the work: the goal neither reads a status from that turn nor sends Claude back. It pauses, and
  its line names the hook's `stopReason` (Claude Code's own "Stop hook prevented continuation"
  when the hook gave none).

  So "All green. GOAL STATUS: MET", then a commit whose hook
  fails, then a thinking-only end is not MET. A thinking block's text never counts as said: in
  Claude Code's "updates" thinking display it is shown as an answer line, and the reader marks it
  as a thought. A later turn's end never gives a status, but the reminder's own answer still
  does when a delivery (a task notification, a peer's message) started the next turn before
  Switch read it, which can be minutes while a subagent's conversation is open or the tab is
  being carried. Switch then reads the reminder's turn up to its own end and nothing later, only
  when all of these hold: that end, before the delivery, is on record (not guessed or
  remembered), and the delivery meant is the first one after the reminder, however many came
  before the read; the reminder is the newest
  one recorded for the goal's current text; Switch
  entered a reminder at or before it since the goal was set, edited or resumed; no other prompt
  sits inside that turn; and nothing follows its end before the delivery (a Stop hook continuing
  the turn, a tool call, an Esc or another answer means no status). The final-text rules apply
  unchanged. This path needs no rest of the screen: a delivery that started a turn of its own
  shows the reminder's turn, hooks included, was over. A missed status still costs one reminder. What is guaranteed: a status is taken only from a
  turn that a reminder Switch entered for the goal's current text started, or from the
  handover's own first turn when the handover named the goal in its current text; and only from
  that turn's final, non-thought text, read by the strict line rule below.

  The handover's first turn is the one exception, as the handover's document tells the new
  session the goal and the status line. It applies only when all of these hold: the handover's
  goal section names the goal's current text (Switch records the goal the document names, and
  the first message it sends, when the handover continues; a goal edited while the handover was
  written, reviewed or waiting, or set after it was written, gets no exception); and the turn
  that ended is the session's first, started by that very message and nothing else (no
  delivery, no other message before or after it). A slash command typed at rest after that turn
  ended (Switch's own `/rename` after a handover in place, a quick `/model` or `/effort`) is no
  message: its record and its output do not move the turn's end, so the status is still read
  from the handover turn's final text. A command that starts a turn of its own (a custom command
  such as `/review`), or anything else between the first message and that text, means no
  status. The first turn the goal sees can be another
  one: a subagent's view may have been open, or the tab not yet verified, while the handover's
  turn ended and a notification or a message typed in the terminal started the next. Such a
  turn gives no status; its end sets where the user's messages count from, and the first
  reminder goes.

  The protocol is strict and the reader small, because reading the goal's state out of free prose
  kept failing on restatements, lists, negations and conditionals
  ([history](DESIGN-HISTORY.md#how-a-goals-status-was-read)):

  - Only the last non-empty line is read, and only if it is outside a code block (fenced, or
    indented by four spaces or a tab) and not a block quote. A fence closes only on a line of
    nothing but its own character, at least as many (a "```text" line inside it is its text),
    and a text line right after a `>` line continues the quotation until a blank line. No other line of the reply is ever
    read: instructions repeated back, recaps ("Last time I wrote: GOAL STATUS: MET"),
    checklists, headings and negations anywhere else cannot trigger anything, and a status line
    followed by any other line says nothing.
  - The plain line is exactly `GOAL STATUS: MET`, `GOAL STATUS: BLOCKED - <why>` or
    `GOAL STATUS: WAITING - <what for>`, with a real reason in the latter two cases.
    Capitalization, spaces and the ASCII dash are part of the protocol. Markdown decoration,
    list examples, HTML comments, extra punctuation and a bare WAITING do not count.

  Nothing read is one more reminder, bounded by the limits below, so a status line Claude got
  slightly wrong costs a reminder, never the goal. A reply whose last line is a whole BLOCKED or
  WAITING line pauses or waits even if the lines above restate the protocol; that is the cheap
  mistake (one click on Resume).
  The status line is read before the limit and even before the first reminder after a handover
  (which tells the new chat the protocol). Nothing overrules BLOCKED but the user: Resume, or a
  message of the user's own recorded after the BLOCKED turn ended, which is the answer and takes
  the reminders up again (below). A wrong match costs one click.
- **Waiting** (owner, 2026-12-03). A task notification, a peer's turn or a user message wakes
  the goal. Its next reminder waits for that turn to end. An external dependency such as CI may
  never start a turn, so Switch can also ask Claude to check on it. A WAITING reason's first
  whole-number English duration sets the first delay, with five minutes added. For example,
  “CI on batch PR #210, about 40 minutes” at 04:14 makes the nudge due at 04:59. Without a
  duration, Settings › Claude tabs › Chat › **Remind a waiting goal after** supplies the delay (1–240 minutes,
  default 30, or Off). Switch saves this for all accounts in `config.json` under
  `chat.goalWaitMinutes`, with 0 for Off. Off turns off every nudge, also one whose WAITING
  reason names a duration and the nudges about background work (its help: “Off: never reminded”).
  The goal line reads “Claude is waiting · reminder at 04:59” in local time, or “Claude is
  waiting · reminders off”. A time not today carries its weekday within the coming week (“reminder at
  Sat 04:19”), else its date (“Dec 12 04:19”). Once due, while a draft, a dialog, a minimized
  window or another gate hold holds it, the line says “Claude is waiting · reminder due, held:
  <hold>” rather than a time already past. The due time and the “It is now” time come from the
  wall clock read at that moment, not from an `Instant` counted since WAITING (which stops in
  sleep and does not follow a stepped clock). A reason’s duration is read from “40 minutes”,
  “40-minute”, “30+ min”, “1h30m” and “an hour”; a single-letter unit counts only in lower case
  (“5 M rows” is no duration); a range (“5–10 minutes”) gives none, and the setting applies.
  In Settings, 0 is Off too, and a value not taken shows the saved one again.

  A shell, subagent, MCP task, workflow or background agent holds the check for as long as it
  remains open; meanwhile the nudges about background work go on by their schedule (above), and
  the line reads “Claude is waiting · reminder at” their time. If it finishes without waking Claude,
  an overdue check goes at the next quiet opportunity. A running monitor changes the line to “Claude is waiting · 1 monitor running”
  (or “2 monitors running”), unless a shell or other open work also holds the check: then the
  background line shows. Monitors are counted from the root conversation whatever is selected (a
  subagent shown in Chat hides none), and while a carried transcript’s monitors are still being
  read the line shows the two-hour time the check already uses; a reader that keeps failing
  stops that wait when a poll fails (not on other commands' errors) rather than holding sleep
  and the nudge for good. A /resume'd transcript with a carried monitor is read again only over
  its last 4 MB for that monitor's report: a report further back is missed and the monitor
  stays open until it ends or expires (accepted, against rereading a whole long session while
  Scanning holds reminders and the rollover). A due check held by a Stop hook says “held: a Stop
  hook”; a deadline already past gets its date, never a weekday. It can wake Claude on its next event, so Switch defers the timed
  check until the later of the ordinary deadline and two hours after the latest WAITING answer.
  A WAITING answer after a nudge starts its own two-hour window. The usual send gates still apply, including
  the Off setting and other open work. If the last monitor ends first, the ordinary nudge
  deadline applies again. Deliveries from monitors and scheduled wakes can start a new turn.
  The check quotes the WAITING reason, names the original and current local times, and asks
  Claude to continue and give its goal status.
  Both tab engines use their normal reminder gate and delivery path, including hidden tabs.

  If the check's own turn also ends WAITING, a fresh duration supplies the delay plus five
  minutes. Otherwise the previous delay doubles. These repeat delays are capped at two hours.
  The goal never pauses on WAITING (owner, 2026-12-08: hold instead of pause), but after six
  consecutive checks answered WAITING the checks back off whatever Claude estimates: each delay
  is at least double the one before (still capped at two hours), so a goal Claude keeps saying it
  waits on is looked at no more than every two hours (release review, 2026-12-09). Resume starts
  the counters again. An ordinary reminder answered WAITING and
  each timed check count toward the total reminder cap and leave the streak alone.
  A new non-Switch turn, a user message, another
  status, an edit, pause, clear or handover ends this sequence.
- **The limit**: after this many reminders in a row (Settings › Claude tabs › Chat › Reminders in a row,
  `chat.goalNudges`, 5 by default, 1 to 50) the next turn end pauses the goal instead.
- **The limit in all**: a handover starts the count in a row again, so a goal that is never met
  would otherwise be handed on for ever. After three times the limit in all (15 by default)
  since the goal was set or last resumed, handovers included, it pauses ("Goal paused · 15 in
  all"). Resume starts both counts again.
- **A message of the user's** no longer pauses the goal (owner, 2026-12-02: "don't pause goal
  when I write something"; until then it did, as Stop does). A message is a prompt of the user's
  own on record after the goal was set (typed in Chat or in the terminal, also one handed into a
  running turn, and a second copy of the reminder's words after one Enter). A slash command is no
  message (the `/rename` Switch sends after a handover, a chip's `/model`), nor is a shell line
  (`!`, recorded as Claude Code's own shell rows; a prompt starting with `!` is kept out too), nor
  a reminder of Switch's for an earlier wording of the goal. Each message counts once
  (`Goal::heard`; a rewritten transcript, a new reading, forgets what was heard):
  - A running or waiting goal goes on. Its count in a row starts again from nought (the limit is
    for reminders nobody answered; the limit in all still counts). Nothing goes into the
    message's turn; when that turn has ended the next reminder goes, through the same gate.
    A message inside the reminder's own turn (at or after its prompt and before its end: typed
    into it, or a second copy of its words) takes that turn's status away: it is no longer the
    reminder's turn alone, so a MET, BLOCKED or WAITING at its end is not read and one more
    reminder goes instead. A message recorded after that end (also one Claude Code released from
    its queue then) leaves the status as it is.
  - A blocked goal takes the message as its answer when it was entered after the BLOCKED turn
    ended. One typed into that turn is not, nor is one Chat queued into it that Claude Code
    released as the next prompt once the turn was over (it was written before BLOCKED could be
    read): Chat remembers where the last messages it entered into a running turn went in
    (`queued::Entered`, terminal and JSON tabs; the goal's `user_entered`), and such a message is
    heard without answering. Each entry is paired with exactly one prompt, as the queue's bubbles
    are: the first after its Enter that reads the same and that no earlier entry took, so the same
    words typed again at rest after BLOCKED ("continue") are the answer. Entries belong to one
    session and one reading of its transcript: following another session (`/clear`, a handover's
    `/clear`, a JSON tab's reset) forgets them, since the new session's reader starts at the same
    generation and old offsets would pair with its prompts; nothing is paired while a subagent's
    conversation is open (the model then holds the agent's records). Pairing looks on from where
    it last stopped and compares last words before anything that allocates. Entries are kept until
    paired (a JSON message Stop put back goes, matched as a prompt is, attachment paths in front),
    never dropped because the input rested, so a queued message does not read as typed at rest
    because Chat forgot it. Past 32 unpaired ones the oldest goes conservatively: until an entry
    entered after it is paired (Claude Code releases its queue in order), a prompt no entry pairs
    with reads as entered where the dropped one was, so it is no answer. The cost the other way is
    a terminal message Esc gave back and sent again later with the same words, which then does not
    answer either (Resume does). BLOCKED counts from its own record (the turn's
    final text, which is where the goal takes the turn's end): a message entered after Claude Code
    wrote it is the answer. Only one entered in the instant between the terminal drawing BLOCKED
    and Claude Code writing that record reads as queued into the turn (Chat shows BLOCKED only
    from the record); the screen's time is not compared with transcript offsets. The answer makes the goal run again as after Resume (counts at
    nought, from where the transcript ends), and the first reminder goes after the message's
    turn; the look that takes the goal up sends nothing itself (its facts were read for a goal
    that sends nothing), the next look decides with all of them (review of `round3`). The window keeps reading a blocked goal's transcript for that, in the tab that shows
    it; a hidden tab is not polled for it, since the user writes in the tab shown. A goal carried
    through a handover while blocked still needs Resume (the new session's records are not
    judged until its first turn ends, which a paused goal does not wait for).
  - Any other pause (Pause, Stop, the limit, a restart) is not answered by a
    message: Resume takes it up.
  Typing alone only holds the reminder, as above.
- **The send asks everything again.** Right before a reminder is typed, `goal_send` asks the same
  hold as the look that allowed it (`goal_hold`: the window minimized or a dialog over it, the
  drawer's terminal focused in the tab shown, a handover or compact job of the session, the
  rollover's ask, the full context, and the gate), not the gate alone.
- **Stop** on a running turn, in a terminal tab or a JSON tab, is the user taking over: the goal
  pauses until Resume ("you paused it or stopped a turn"). A Stop that stopped nothing changes
  nothing.
- **Resume** (one click on the chip's row, or the menus) starts again from where the transcript
  ends now, with the counter at nought; it also takes a met goal up again. **Pause** is the same
  pause by hand.

**Main session only.** The reminder is typed only into the main session's idle input, in the tab
whose session is the goal's. Before every send the tab's live records are read again, as for a
`/rename`. A `/btw` side chat has no turn end after a reminder on record in the main transcript
and draws over the input, so it gets nothing (not recorded yet: TODO). A tab whose session
changed underneath (`/clear`, `/resume`, `/fork` by hand) loses the goal at once and nothing is
sent into the other session; the goal stays with its session.

**Where it is kept, and restarts.** The text is kept per session in `marks.json`
(`sessions.<id>.goal`), with the session's name and its handover links: the goal belongs to a
session, not to a tab, and the saved tab list holds identifiers only. Whether it runs, its
counter and what it waits for are the window's and are not saved. So a session that is opened
again (Switch restarted with its tabs restored, the session resumed later, a tab that went back
to it) has its goal back **paused**, until Resume: a window never sends into a session it was
not told to in this run, least of all into several restored tabs at once. A met goal is
forgotten on disk (the tab still shows "Goal met" until it is cleared); Clear forgets it. While
`marks.json` is read-only in a window nothing is saved, but the window's own copy changes all
the same, so a goal cleared or carried there does not come back paused in that run.

**Through a handover.** The goal follows its session only through Switch's own handover. The
handover's Markdown gets a section `## Goal kept by Claude Switch` (after the summary, whose
first heading stays `## Goal`) with the goal and the status line protocol, in the reminder's own
words, from every route: the dialog,
the automatic handover and `compact` on the command line read the goal from `marks.json`. The
reminders themselves are left out of the handover's "User prompts" (their work stays with the
turn before). When the handover continues, in place or in a new tab, the goal is set again on
the new session with the counter at nought and removed from the old one (tab and `marks.json`):
running stays running, paused stays paused, a met goal is not carried; with no tab that had it
(a handover from the list or the command line) it arrives paused; a goal set in the tab for
its new session while the handover ran is left alone. While a handover in place has
the tab the goal is frozen, and the tab moving to the new session does not count as another
session underneath. The new session's first prompt is the handover, not a message of the user's:
the user's messages count from its first ended turn, after which the `/rename` goes, then the
first reminder. A handover in place that fails after `/clear` leaves the tab without the goal
(the old session keeps it).

**The automatic handover goes first.** Both wait for an ended turn, and a reminder sent the
moment a turn ends would leave the handover's watcher (every 5 seconds) no ended turn to see. In
a tab started with Claude Code's compaction off, the goal therefore checks the handover's own
threshold itself, from the context size Chat already reads, before every reminder: at or past
it, no reminder goes ("the context is full: make a handover to continue") whatever the handover
setting says now and whether or not it already asked for this session, since such a tab has
nothing else to keep its context in bounds. The handover then finds the turn ended, and the goal
goes on in the new session. The counter in a row starts again with each handover, so an
automatic handover does not end a goal; the limit in all (above) bounds it across handovers.

**What shows.** Chat: in the row over the toolbar (the running shells' row), a chip "Goal · 2 of
5" (reminders counted toward the limit; "Goal · waiting", "Goal paused", "Goal paused · 5 of 5",
"Goal blocked", "Goal met"), **Pause** or **Resume** beside it, then what it waits for or why it stopped and the goal
itself, cut at the row's end. The chip opens a menu: Edit goal…, Pause or Resume, Clear goal.
The tab has a small ring (the accent while it runs, grey otherwise) whose tooltip is the same
line; the tab's menu has the same three entries. A tab with a running goal is read while hidden
too: its transcript and its goal once a second (`goal::POLL`).

## Continue after a usage limit

What existed (2026-12-04): Claude Code's own `autoContinueAtUsageLimit` (Settings › Claude Code ›
Advanced, on by default for claude.ai plans) waits for the reset and records an
`auto_continuation` turn, which Switch already reads as a turn nobody typed (it wakes a waiting
goal, see "A goal kept by Switch"). The limit's API error notice closes the turn
(`turn_closed`), and the usage popup and warnings read the OAuth usage endpoint. Missing were: a
terminal tab with that setting off, or a JSON (`-p`) run, where nothing carries on; a goal, which
sent its next reminder straight into the limit (each counting toward its reminder limit); any
line saying when the session goes on, or a way to stop it; and the JSON run's `rate_limit_event`,
which was read as a quiet line.

Built (`claude_switch_core::limit`, `view/chat/limit_wait.rs`), behind Settings › Claude tabs › Chat ›
"Continue after the usage limit" (`continueAfterLimit`), **off by default** until a real limit
notice has been recorded and checked; off, nothing is shown, held or sent:

- **The stop** is read afresh on each look, never stored: the main conversation's newest item,
  other notices skipped, is an API error notice whose text is the usage limit (`is_limit_text`:
  "limit reached", "hit your … limit", "usage limit", "resets"; "You've used 90% of …" and
  "approaching" are warnings, not a stop), and no prompt or delivery started a turn after it
  (Claude Code's own continuation writes an `isMeta` record that shows no item, but moves
  `delivery`). A subagent's conversation being open shows no stop.
- **The reset** comes from a JSON run's newest `rate_limit_event` with status `rejected`
  (`resetsAt`; kept with its `rateLimitType` and arrival time, and used only when it arrived
  within five minutes of the notice's own timestamp), else from the notice's text: the older form
  `…|<unix seconds>` (or milliseconds), or "resets 3pm", "resets 3:30pm", "reset at 3 pm",
  "resets 15:00", "resets Dec 8, 9am". A clock time needs the notice's own timestamp (without it
  the reset is unknown); it is the next such time after the notice, except that a time at most
  15 minutes before the notice means today (written just after the reset). The clock time is the
  machine's local time for that date (its daylight-saving rules, not today's offset): Claude Code
  writes the user's zone ("(local time)" or its IANA name, normally the machine's), and Switch has
  no zone database to convert another zone; "UTC" is honoured. A reset Switch cannot read sends
  nothing: the row says to continue by hand.
- **Claude Code's own continue first.** Its `autoContinueAtUsageLimit` is read for the tab
  every 30 seconds while a stop is shown, in Claude Code's order: the machine's
  `managed-settings.json`, the project's `.claude/settings.local.json` and `.claude/settings.json`,
  then the account's `settings.json`; the first that sets it decides, and none means on (Claude
  Code's default: its description says it waits for the reset and continues, and that with it off
  the limit dialog offers the wait as a choice). On: Switch sends nothing and shows "Claude Code
  continues by itself after …"; if no turn has started ten minutes after the reset
  (`CLAUDE_CODE_FALLBACK`), Claude Code did not continue, and the row offers **Continue** and a
  running goal's reminder may go. A JSON tab does not count on it (see JSON-MODE.md). Off:
  Switch's continue goes at the reset plus two minutes (`GRACE`).
- **A wake from sleep** adds two minutes: between two looks the wall clock ran more than 30
  seconds further than a clock that stops while the computer sleeps (Windows'
  `QueryUnbiasedInterruptTime`). Looks far apart while awake are no wake: the window looks only
  when the next step is due.
- **Only a stop this run saw before its reset goes by itself.** A stop first read already past its
  reset (a restart, an old session opened) shows "Reset" with a **Continue** button and sends
  nothing until pressed. The same holds for a further try of a continue kept from an earlier run:
  only this run's own unanswered continue is tried again by itself.
- **The continue** is "Your claude.ai usage limit has reset. Continue the task you were working on
  when the limit was reached; do not repeat work that is already complete." (Claude Code's own wording, 2.1.335), sent as Switch's own paste through the same gate as a goal's
  reminder: the newest records read (`current_sample`), never over a draft, recent typing in the
  terminal, a card or menu (the rate-limit menu Chat copies into a card holds it until answered),
  a queued send, a handover, a dialog over the window, and only with the session at rest; Enter
  only on its echo. In a JSON tab it is one message (`say_text`). A hidden tab is read once a
  second while a continue is pending or its turn runs (the window wakes for it), so a stop and
  Claude Code's own continuation are seen there too.
- **A running goal**: its reminders are held while the stop waits ("waiting for the usage limit
  to reset"), or for good when it cannot continue ("stopped on the usage limit"). Once due,
  Switch sends nothing of its own, the row says "Reset · the goal's reminder goes next", and the
  goal's reminder is the continue; it is counted as one only once it went in (Enter taken, or the
  JSON message written), also when its prompt record was read first, so a reminder held by a
  draft counts nothing. A stop that offers Continue does not hold the goal.
- **No loop**: each stop is continued from at most three times, three minutes apart, and only
  while no turn has started (`RETRY`, `TRIES`). If the limit stops the session again with no
  answer or tool call since Switch's continue, nothing more is sent ("Hit again right after the
  continue"); a stop after Claude did work is a new stop.
- **Kept per session** in marks (`usageLimit`: the cancelled stop, the stop continued from, its
  time and tries), so a restart neither forgets a cancel nor continues a stop again after the
  limit hit right back. A cancel or continue made before the tab knew its session is that
  session's.
- **Shown** in Chat's row over the toolbar, in place of the goal's: "Usage limit · Continues by
  itself at 15:02" with **Cancel** (also after a continue while it may still go again), which
  drops the continue for that stop only; and in the tab's tooltip in either layout. The button's
  click is decided by the row as it was painted: a click on the limit's button never pauses or
  resumes the goal.

Not verified live: no limit notice or `rejected` event was recorded (running into a limit costs a
paid session), and whether Claude Code's own continue works in a JSON (`-p`) run is not known
(Switch does not count on it there). The forms are the documented and
field-reported ones; a recording should be added to the core's tests when one occurs, and only
then should the setting be considered for on by default.

## Pictures into the CLI

Ctrl+V, Ctrl+Shift+V and the palette's Paste send clipboard text using the terminal's usual paste
mode. With no text they send `ESC v` (Alt+V), so Claude Code reads its clipboard image directly.
The Attach picture button opens the toolkit's file picker. File drops arrive through the host's raw
winit hook (one file at a time, without a drop coordinate); the shown terminal tab receives the batch.
Both routes send space-separated paths, with whitespace-containing paths in double quotes, and use
bracketed paste only when requested by the program. They do not send Enter.

## Appearance

The Appearance page controls the window. The window theme is System, Light or Dark;
`--theme light|dark` overrides that preference. A dark and a light palette are chosen separately
(saved as `darkTheme` and `lightTheme` under `appearance`), each shown as a grid of equal cards,
five across at every Settings width: a small window drawn in the palette (title bar, side pane,
text, accent button, and a terminal with five of its ANSI colours) above the whole name. A custom
name too long for its card is elided, with the full name in a tooltip on hover. The chosen card has
an accent border and a check; hover lightens a card; the keyboard ring is the toolkit's, outside the
card (or round the whole line when its choice is on another line). Each line of cards is one form
choice row plus empty spacer rows (`tiles::line`), so the next setting starts below the cards; a
press between cards does nothing, and keyboard focus scrolls the whole line into view.
A click on the card chooses it; Tab focuses a row and Left/Right or Home/End changes
the choice. On a row without the current selection, Right starts at the first swatch, Left at the
last, and Enter or Space leaves the selection alone. Terminal presets use the same control.
Dark: Neutral (the toolkit's dark), Near black, Warm,
Blue-grey and High contrast (the toolkit's); light: Paper, Warm, Cool (the toolkit's light, warm and
cool) and High contrast. Every palette has its own terminal colours, which Automatic terminal colours
follow; the table of palettes and their terminal colours is `termtheme/palettes.rs`, the one place
to change them. An unknown saved id (from a newer version) is kept and shown as the first palette.
Windows high contrast takes priority over all of them. The toolkit's appearance model supplies the
accent options (Default, System or Custom), dialog and menu corners, optional soft shadows, and
the system-aware motion policy. Default uses Claude's clay on built-ins (held to 7:1 on the
high-contrast ones) and the saved accent on named themes.
Mica and Acrylic are optional on Windows 11 22H2 or later; the title bar is capped at 15%
compositor colour. Terminal opacity is set separately below. The tab strip stays opaque.

Named palettes are stored by stable `user-` id under `appearance.themes`. The existing
`darkTheme` and `lightTheme` keys select them as well as built-ins; no settings rewrite is
needed to upgrade. The name is display text, never a path. Window surfaces and automatic
terminal colours resolve by id, even when two palettes have identical window colours.
Theme files are versioned JSON containing only a name, base palette and `#RRGGBB` colours.
Import validates the whole file including all 16 ANSI colours; export creates a new file.

The Appearance library opens the selected dark or light palette as a draft. A built-in is
always copied; a user theme can be renamed, updated or saved under a new name. Generate shades
rebuilds surfaces, text and terminal colours from the draft's page and accent. Edits stay in
the form until Save. The editor reports the weakest text, dim text, selection, accent or terminal
pair, or the focused ANSI colour against the terminal background. Contrast below 4.5:1 is
flagged, not forbidden. The existing system/custom accent choice and Windows high contrast
still take priority. Settings use switches for booleans and segmented controls for short plain
choices. Session and folder context menus use the same switch drawing for pinned/hidden states.

Automatic terminal colours use the chosen palette's terminal colours (Neutral is `#101010`).
Match window uses the window bar background. Custom uses the background, text and accent picked on
the Terminal page; the renderer adjusts pairs below 7:1. An applied colour takes effect at once, and 9–24 logical px font-size
changes resize all open screens and pseudo-terminals. Cursor shape and background opacity are
described under [Terminal cursor and backdrop](#terminal-cursor-and-backdrop).

The four colour rows (accent, terminal background, text and accent) use the toolkit's confirming
picker (`Form::show_as_colour_with_confirmation`). The picker previews a choice without saving it;
Apply, Enter or a press outside the picker saves it, and that press activates nothing underneath.
Cancel and Escape put the opening colour back. Tab reaches both buttons. Held Enter or Escape
repeats are ignored while the picker is open, so the key that opened it cannot also close it.

Tab marks, hover, menu entrances, the dialog dimmer, sessions-list selection and settings controls
animate briefly. Reduce motion snaps them to their targets, as does the system setting. Tab content
switches instantly; terminal text never cross-fades. Real-mode running-session scans are unchanged,
but a polling tick no longer redraws the window unless visible state changes.

## Settings pages

Settings opens on General. The rail groups Chat and the Claude Code pages under Claude tabs.
Native tabs has Models, Permissions, Tools and Instructions. See [Native agent](NATIVE-AGENT.md).
The internal page names in `dialogs/settings.rs` still route callers such as the tab menu.
A provider opens its own detail form. Chat opens the quick commands editor and Handovers opens
the summary texts. The OpenCode writer test lives with the summary writer on Handovers.
The bridge controls sit above the list of workers from `workers.json` in Workers
(`workers_page.rs`). Each entry describes what runs, whose bill it is, its model and effort,
and has a **Test** that runs `node workers.mjs test <name>` when pressed.

Only the current page scrolls. Up and Down change
categories when the list has focus, Tab enters the page, and Escape dismisses a popup before
closing Settings. Each window remembers the last page while it runs; category selection is not saved.
A category switch cross-fades the old page into the new one in 140 ms (the toolkit's
`PageTransition`; the old page is drawn once more in the first frame and blended away). The app's
Reduce motion, Windows' reduced-motion setting and high contrast make it instant.

Controls still apply live. An ordinary config save, under the settings lock, re-reads the file and
applies only the fields this window edited against its loaded baseline, inside groups such as
`appearance` and `notifications` too, so two windows can change different settings. Only a field
both windows changed differently is refused, with a notice naming it; the other window's value is
kept and this window reloads the current settings, without asking for a restart. It never republishes
the separately persisted usage opt-in or handover consent; the tab-restore preference still uses
`window.ini`. Switching categories does not write settings.

**Peek.** Settings dims the window, so a palette, the backdrop, terminal colours or the Chat
reading width can't be judged under it. The **Peek** button (an eye, at the top right of the page's
card on its title's line; Close stays in the footer; tooltip "Hold to see the window without
Settings") hides the dim and the dialog while the left button is held on it, and Space does the
same while held when Settings has the keyboard and what has focus does nothing with Space: the
category list, no control, or a number. A text box, switch, segmented choice, palette card, button,
Close or an open dropdown or picker keeps its Space, and Space with Ctrl, Alt or Shift does not
peek. Both fade the layer (a snapshot of the window under it, blended) over 120 ms each way, instant
with Reduce motion, Windows' reduced motion or high contrast; when settled nothing of Settings is
drawn, so Mica or Acrylic shows exactly as without it. A pill at the top centre, under the title
bar ("Peeking · let go to return to Settings", an eye, accent border on the popup surface) says
what is happening. Settings keeps its page, scroll and focus, and nothing is saved by a peek.
While peeking the app swallows every press, key, wheel, text and pointer move (`AppState::
peek_event`), so nothing reaches the window under it; only the release of what started the peek
ends it: the left button anywhere (the press captured the mouse, so a release outside the window
arrives too), or Space's key release, which the host does not reduce and the app reads in its raw
winit hook. Losing the keyboard (Alt+Tab, a click in another window) ends any peek.

## Claude Code's /config

Claude Code keeps the choices of its `/config` panel (Settings › Config) in two files of the
account's CLI folder: the user `settings.json` and the global `.claude.json` (for the first account
`%USERPROFILE%\.claude.json`, beside the folder). Settings › Claude Code edits a few of them and
Settings › Claude Code › Advanced the rest (below).

**Where the list comes from.** Taken from Claude Code **2.1.332** (`claude --version`) on
2026-11-28, read only: the `/config` panel's entry list in the bundled JavaScript of
`%USERPROFILE%\.local\bin\claude.exe` (each entry's `id`, `label`, `value` expression, `options`
and the writer its `onChange` calls: the user-settings writer for `settings.json`, the
global-config writer for `.claude.json`), the global config's defaults (the function that builds
a fresh `.claude.json`, which also drops keys that equal their default when it saves) and the
settings schema's descriptions. Many entries only show when a feature flag, the plan or the
terminal allows; "shown when" says so. `tools/screen-recorder/scripts/config-list.txt` (written by `tools/screen-recorder/config-list.py`)
searches `/config` for each label Switch writes, so a recording shows which ones an account sees.
`crates/core/src/cc_config.rs` holds the same table for the page, and `tools/cli-compat.ps1`
checks that an installed Claude Code still has each of its keys and labels. Up to 2.1.337 it
finds them in the bundled JavaScript (`key:`, `"Label"`). From 2.1.339 the JavaScript is compiled
and only a table of its strings is readable, so it looks for the bare names there, a weaker check.

Store: **S** `settings.json` (user scope), **G** `.claude.json`. Page: **CC** Settings › Claude
Code, **Adv** Settings › Claude Code › Advanced, **—** left out (why, after the table). The default
is in bold, or named.

| # | Label in /config | Key | Store | Values | Shown when | Page |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Auto-compact | `autoCompactEnabled` | G | **true**, false | always | CC |
| 2 | Idle compaction | `idleCompaction` | S | **true**, false | feature flag | Adv |
| 3 | Continue automatically at usage limit | `autoContinueAtUsageLimit` | S | **true**, false | claude.ai plans | Adv |
| 4 | Use this machine's settings in cloud sessions | `remoteHomeSettingsMode` | G | `forward` or not | remote sessions available | — |
| 5 | Unattended commands from cloud sessions on this computer | (Claude Code's consent store) | — | Allowed, Not allowed | remote tools available | — |
| 6 | Switch models when a message is flagged | `switchModelsOnFlag` | S | absent (not asked yet), true (switch automatically), false (ask each time) | flagged-message fallback available | Adv |
| 7 | Show tips | `spinnerTipsEnabled` | S | **true**, false | always | Adv |
| 8 | Claude-drafted feedback | `feedbackDrafts` | S | **notify**, quiet, off | feature flag | Adv |
| 9 | Reduce motion | `prefersReducedMotion` | S | **false**, true | always | Adv |
| 10 | Show Clawd carrying files | `clawdFileProgressEnabled` | S | **false**, true | internal flag, connectors | — |
| 11 | Thinking mode | `alwaysThinkingEnabled` | S | **absent or true** (on), false | always (locked on for some models) | Adv |
| 12 | Fast mode (model) | `fastMode` | S | **absent**, true | fast mode available | — |
| 13 | Prompt suggestions | `promptSuggestionEnabled` | S | **absent or true** (on), false | feature flag | Adv |
| 14 | Session recap | `awaySummaryEnabled` | S | **absent or true** (on), false | always | Adv |
| 15 | Rewind code (checkpoints) | `fileCheckpointingEnabled` | G | **true**, false | checkpointing available | Adv |
| 16 | Synced project memory (this directory; applies next session) | (per-folder memory state) | — | on, off | org memory available | — |
| 17 | Synced project memory writes | (per-folder memory state) | — | on, off | org memory writes allowed | — |
| 18 | Dynamic workflows | `enableWorkflows` (also removes `disableWorkflows`) | S | **absent** (by plan), true, false | workflows available | Adv |
| 19 | Ultracode keyword trigger | `workflowKeywordTriggerEnabled` | S | **true**, false | workflows available | Adv |
| 20 | Dynamic workflow size | `workflowSizeGuideline` | G | **absent** (small on Pro, else medium), small, medium, large, unrestricted | workflows available | Adv |
| 21 | Artifacts | `enableArtifact` (also removes `disableArtifact`) | S | **absent** (on once available), true, false | artifacts available | Adv |
| 22 | Verbose output | `verbose` | G | **false**, true | always | CC |
| 23 | Terminal progress bar | `terminalProgressBarEnabled` | G | **true**, false | always | Adv |
| 24 | Show status in terminal tab | `showStatusInTerminalTab` | G | **false**, true | feature flag (`tengu_terminal_sidebar`) | Adv* |
| 25 | Show turn duration | `showTurnDuration` | G | **true**, false | always | Adv |
| 26 | Precompute compaction | `precomputeCompactionEnabled` | S | **true**, false | feature flag (`tengu_sepia_moth`) | Adv* |
| 27 | Show message timestamps | `showMessageTimestamps` | G | **false**, true | feature flag (`tengu_silk_hinge`) | Adv* |
| 28 | Time format | `timeFormat` | S | **auto**, 12-hour, 24-hour, 24-hour-utc | always | Adv |
| 29 | Default permission mode | `permissions.defaultMode` | S | **absent**, default, plan, acceptEdits, auto, … | always | CC |
| 30 | Worktree base ref | `worktree.baseRef` | S | **fresh**, head | always | Adv |
| 31 | Use auto mode during plan | `useAutoModeDuringPlan` | S | **true**, false | always | Adv |
| 32 | Respect .gitignore in file picker | `respectGitignore` | G | **true**, false | always | Adv |
| 33 | Skip the /copy picker | `copyFullResponse` | G | **false**, true | always | Adv |
| 34 | Copy on select | `copyOnSelect` | G | **true**, false | fullscreen renderer | Adv* |
| 35 | Auto-scroll | `autoScrollEnabled` | G | **true**, false | fullscreen renderer | Adv* |
| 36 | Agents view | `leftArrowOpensAgents`, `defaultToAgentsView` | G | shown, not changed there | agents view available | — |
| 37 | Auto-update channel | `autoUpdatesChannel` | S | shown, not changed there | always | — |
| 38 | Theme | `theme` | S | dark, light, … | always | CC |
| 39 | Local notifications (Notifications) | `preferredNotifChannel` | G | **auto**, terminal_bell, iterm2, iterm2_with_bell, kitty, ghostty, notifications_disabled | always | Adv |
| 39a | Show previews in local notifications (2.1.348) | `showNotificationPreviews` | G | **true**, false | always | Adv |
| 40 | Push when actions required | `inputNeededNotifEnabled` | G | **false**, true | push notifications available | Adv |
| 41 | Push when Claude decides | `agentPushNotifEnabled` | G | **false**, true | push notifications available | Adv |
| 42 | Output style | `outputStyle` | the folder's `.claude/settings.local.json` | default, explanatory, learning, … | always | — |
| 43 | Default view | `defaultView` | the folder's `.claude/settings.local.json` | **default**, transcript, chat | feature flag | — |
| 44 | Language | `language` | S | **absent** (English), any language name | always | Adv |
| 45 | Editor mode | `editorMode` | G | **normal**, vim (emacs reads as normal) | always | Adv |
| 46 | Question auto-continue timeout | `askUserQuestionTimeout` | S | **never**, 60s, 5m, 10m | not set by policy | Adv |
| 47 | Claude-proposed goals | `modelProposedGoals` | S | **auto**, alwaysAsk, disabled | feature flag (`tengu_propose_goal`) | Adv* |
| 48 | Show last response in external editor | `externalEditorContext` | G | **false**, true | always | Adv |
| 49 | Show PR status footer | `prStatusFooterEnabled` | G | **true**, false | always | Adv |
| 50 | Model | `model` | S | **absent** (default), opus, sonnet, … | always | CC |
| 51 | Diff tool | `diffTool` | G | **auto**, terminal | an IDE is connected | Adv* |
| 52 | Auto-connect to IDE (external terminal) | `autoConnectIde` | G | **false**, true | outside an IDE terminal | Adv |
| 53 | Auto-install IDE extension | `autoInstallIdeExtension` | G | **true**, false | inside an IDE's own terminal | — |
| 54 | Claude in Chrome enabled by default | `claudeInChromeDefaultEnabled` | G | **false**, true | always | CC |
| 55 | Teammate mode | `teammateMode` | G | auto, tmux, iterm2, **in-process** | agent teams on (`CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS` or `--agent-teams`, and a flag) | Adv* |
| 56 | Enable Remote Control for all sessions | `remoteControlAtStartup` | G | **absent** (default), true, false | Remote Control available | Adv |
| 57 | Dialog expiry | `dialogExpiry` | S | **absent** (default), 60s, 5m, 10m, never | not set by policy | Adv |
| 58 | Messages from your other sessions | `crossSessionInbound` | S | **absent** (default), accept, hold, refuse | cross-session messages on | Adv |
| 59 | Always deliver in this session | (this session only) | — | off, mine, anyone | cross-session messages on | — |
| 60 | Delivery notices to and from cloud and Remote Control sessions | `remoteMessageReceipts` | S | **on**, always, off | cross-session messages on and a feature flag (`tengu_toasty_phoenix`) | Adv* |
| 61 | Show external CLAUDE.md includes dialog | (the folder's project entry in `.claude.json`) | G | true, false | a project with external includes | — |
| 62 | Use custom API key | `customApiKeyResponses` | G | approved or not | `ANTHROPIC_API_KEY` set | — |

The 46 entries an account saw in 2.1.332 begin with Auto-compact, Idle compaction, Continue
automatically at usage limit, Switch models when a message is flagged, Show tips, Claude-drafted
feedback, Reduce motion, Thinking mode, Fast mode, Prompt suggestions, Session recap, Rewind code,
Dynamic workflows, Ultracode keyword trigger, Dynamic workflow size, Artifacts, Verbose output,
Terminal progress bar, Show turn duration and Precompute compaction: the order above, less the
entries its flags hide.

**Adv\*** marks an entry `/config` lists only in some contexts. A recording of `/config` on
2026-11-28 (a signed-in account, an ordinary terminal, the recorder's tab) found 34 of the 43
labels; the nine missing were eight Adv\* rows and Auto-install IDE extension, each hidden by its
condition, none renamed (the keys check finds every label in the bundle). Precompute compaction
was visible then but hidden in the 2.1.334 CI recording. The conditional entries stay on the page
because a Switch tab can be in that context (fullscreen mode, an IDE connected through Auto-connect
to IDE, agent teams on) or Claude Code turns them on per account. Their help line ends with when
they apply ("In fullscreen mode.", "With an IDE connected.", "With agent teams.", "If Claude
Code enables it." or "If enabled." for a flag), from `cc_config::WHEN`, and the recording's
expectation accepts "No settings match" for them.

Left out of Switch, and why:

- Fast mode: it changes the session's model and price and is only saved when the account may keep
  it; `/fast` in a session decides.
- Remote home settings, unattended commands and synced project memory: consent and identity
  checks Claude Code makes itself, and memory state per folder.
- Show Clawd carrying files: an internal flag.
- Output style, Default view and the external includes dialog: per folder (the folder's
  `.claude/settings.local.json` or its project entry), not per account.
- Agents view and Auto-update channel: `/config` shows them but does not change them there.
- Always deliver in this session: that session only. Custom API key: the approval of a key in the
  environment, which Switch removes from what it starts.
- Auto-install IDE extension: listed only inside an IDE's own terminal (VS Code and the like),
  which a Switch tab never is.
- Model, Effort, Permission mode, Theme, Chrome, Auto-compact, Verbose: on the Claude Code page.

Claude Code 2.1.332 also has a newer storage for user settings behind a flag (`storageV5`); the
page writes `settings.json` as the user-settings writer does without it. Seven of the G keys on
the page are in `settings_sync::PREFS` (Rewind code, Terminal progress bar, Show turn duration,
Local notifications, Editor mode, Diff tool and Auto-connect to IDE): they go to the sharing accounts
at the next sync, as Chrome and Auto-compact do; the other G keys stay with their account.

**Settings › Claude Code › Advanced** shows every **Adv** entry with a switch or a choice (a
segmented control up to four options, else a drop-down), a short line on what it does, and
"· default" after that line while the key is absent (Claude Code's default applies). A set key
gets a row under it, "Claude Code's default: On" with **Reset**, which removes the key; a choice
whose default depends on the plan or on what Claude Code asked has a "Default" option for that
instead. A saved value the page does not know is shown as it is and kept. A few labels are
shorter than `/config`'s so they fit beside the control at the narrowest Settings (the table
keeps both). **Search** at the top filters by label, `/config`'s label, key and help, case aside.

Two sections. "Shared · settings.json of <master>": saved in the master account and brought to the
sharing accounts by the same sync as the Claude Code page (`settings.json` is backed up before it
is replaced). "Per account · .claude.json": an **Account** choice (the master first time); only that
account's file changes. Claude Code holds the whole of `.claude.json` in memory and writes it back
while it runs and when it exits, so while the chosen account may run Claude Code its rows are
read-only: each shows its value as a single option with "Close <account>'s sessions to change
this.", and **Check again** reads again after they were closed. "May run" is any of
(`cc_config::refuse_if_running`):

- a live `sessions/<pid>.json` in the account's own CLI folder, whatever account the session is
  shown under: a desktop app's session of a further account runs in the first account's
  `%USERPROFILE%\.claude` and holds `%USERPROFILE%\.claude.json` (`running::live_folders` keeps
  the folder each record was found in);
- a running-session scan that could not read everything, or found a live process whose record
  names no session yet (one that is starting; not a record written before that process started,
  which an ended process left behind): then nothing tells that the account is free;
- a program in one of this window's tabs for that account (a Claude tab or a sign-in tab that
  started seconds ago may not have written its record yet).

The write checks all of it again, and also refuses when the account has no `.claude.json` yet:
Claude Code makes it on first use, and the sharing seeds a further account's `mcpServers` only
while there is none (`share::seed_mcp`), so a file of one key would stop that.

Every write (`cc_config::save`) reads the file again and compares the key with the value the page
showed; when another program changed it since, nothing is written, an error says so, and the
page shows the current value. Otherwise only the key changes (and, for Dynamic workflows and
Artifacts, the old `disable…` key `/config` removes too); every other key, known or not, is kept
in its place (serde_json's `preserve_order`; a removed key is taken out with `shift_remove`).
The file as read is kept in the backups folder (`settings-backups`, the newest 30 of each name,
`…-settings.json` and `…-claude.json`). The `.claude.json` backup leaves out what is secret in it,
so no second long-lived copy of a credential sits in Switch's folder: `primaryApiKey`,
`oauthAccount`, `customApiKeyResponses` and the `env` and `headers` of every MCP server, the file's
own and each project's (2026-12-01 review). Backups an older build wrote whole are scrubbed the same
way, at start and before the next such backup: each is rewritten through a temporary file and a
rename, one that does not parse is kept as it is, and `args` and `url` are left alone. The new file is written beside it, then the file is read
again and compared byte for byte with what was read, and only when equal renamed over it: the
compare is the last step before the rename. A file that is not a JSON object is never replaced.

For `.claude.json` the write holds Claude Code's own lock folder `.claude.json.lock`, which Claude
Code takes with `proper-lockfile` when that lock is on (its call passes no `stale`, so the
library's 10 s apply; a holder touches the folder every 5 s). Switch never steals an existing
lock by age: a paused writer may still own it. On Windows its own lock directory is created and
held in one operation. It cannot be removed while held, and Windows removes it when the handle
closes, including on process exit. When a `settings.json` save reaches the master but the sync to the other accounts
fails, the page says that the setting was saved in the master account and not shared yet.

Reads and writes run off the window thread (a background job per page); the page shows the
result when it ends, and a change made while one runs is not taken (the row shows its value
again). The page reads the files when it opens, after every change, and on Check again or
another account.

**Settings › Claude Code › Status** shows, for the account chosen on it (the same choice as
Advanced's), what `/status` and `/stats` show that files hold, so nothing is run
(`core::cc_status`). Read off the window thread when the page opens and when another account is
chosen; values are single-option rows, as the toolkit has no label/value row.

- Claude Code: the installed version, the newest folder of `%USERPROFILE%\.local\share\claude\versions`
  (the native installer's), with the version the Advanced table was taken from.
- Account: the sign-in method (a claude.ai login when `.credentials.json` exists, which is never
  opened, and `.claude.json` has `oauthAccount`; else an `apiKeyHelper` in `settings.json`; else a
  `primaryApiKey` in `.claude.json`) and `oauthAccount`'s email, organization and plan.
- Settings in effect: the user `settings.json` (how many keys, or not valid JSON) and a
  machine-wide `%ProgramFiles%\ClaudeCode\managed-settings.json`; a folder's own settings depend on
  the folder and are named only.
- MCP servers in `.claude.json`'s user-scope `mcpServers`, name and transport (eight by name, then
  a count); user memory, `CLAUDE.md` in the CLI folder, with its lines.
- Stats from the account's `history.jsonl` (one line per prompt: `timestamp` in ms, `project`,
  `sessionId`), only its last 8 MiB (the header says so when it is longer): prompts, sessions,
  local days with a prompt, folders. Models used: the newest 40 of those sessions whose
  transcript the session index knows, the last 64 KiB of each, the `message.model` of assistant
  lines (`<synthetic>` skipped), counted once per session.
- Usage is not repeated: a row opens the Usage page (plan usage shows in the top bar).

Left out because only a running Claude Code knows them: the model and permission mode of a
session, whether MCP servers connect, a session's cost and context use, and `/stats`' token totals
(they would need whole transcripts, not the bounded reads above). See TODO.md, item 81.

## Claude Code updates at the start

Chat reads Claude Code's screens and JSON stream, and Claude Code changes often. Its own updater
is off (`DISABLE_AUTOUPDATER`, below); instead Switch installs, at its start and before it opens
any tab, only a version the compatibility check (`.github/workflows/cli-compat.yml`) passed whole.
The check runs the newest release's code with `main`'s scripts and expectations. When only those are
out of date, `.github/workflows/compat-autofix.yml` puts them right without a person
(`tools/screen-recorder/README.md`, "Fixed without a person"); a fix to Switch itself never goes
that way.

### What the check publishes

`claude-code-ok.txt`, UTF-8, LF, written by `tools/write-claude-code-ok.ps1`:

    claude-code-ok: 1
    updated: 2026-12-02
    ok: 2.1.333
    ok: 2.1.335
    withdrawn: 2.1.334

`claude-code-ok: 1` first, then the passed versions as `ok:` lines, oldest first, the newest 20
kept, then the withdrawn ones as `withdrawn:` lines. Switch takes the newest version that is not
withdrawn, never installs or offers a withdrawn one, and ignores keys it does not know (and `#`
lines), so later keys break no older Switch. A list in which nothing counts (every version
withdrawn) is a list with nothing to install, not a broken one.

The grammar is one, written down as test vectors in `tools/claude-code-ok-grammar.txt` that its
three readers are tested against: Switch (`cc_update/list.rs`), the writer
(`write-claude-code-ok.ps1 -CheckGrammar`) and the Forgejo mirror (`CHECK_GRAMMAR`); CI runs
all three. Lines are trimmed of spaces and tabs only (not a no-break space or a vertical tab); the keys `ok:` and `withdrawn:` are case-sensitive, the colon right after them; a value
is a version as `mdshared_app::update::Version` reads one (three numbers without leading zeros,
at most 9 digits each, an optional pre-release of at most 32 characters whose numeric identifiers
follow the same rule; no build metadata), else the whole list is refused.

**Withdrawing a version** (a passed version that turns out bad). The source of truth is a tracked file on `main`,
`tools/claude-code-withdrawn.txt`: one version per line, `#` comments. To withdraw:

    pwsh tools/write-claude-code-ok.ps1 -Withdraw 2.1.335     # adds the line (or edit the file)
    git commit -m "Withdraw Claude Code 2.1.335" tools/claude-code-withdrawn.txt
    git push                                                   # to main

The push starts `.github/workflows/claude-code-withdrawn.yml`, which publishes the newest
release's list again with the file applied. **If any publisher fails or is cancelled, or an older
release becomes latest**, run Actions › Claude Code withdrawals › Run workflow on `main`. This
republishes the latest release with the current withdrawals. If a compatibility pass never reached
the release, also rerun its failed publish job: the withdrawals workflow cannot reconstruct a
check result that was never uploaded. Every publisher fetches the withdrawals file from `main`,
even when its own checkout is a tag or an older commit. The withdrawals workflow also merges the
file from its triggering commit, so a stale API response cannot omit a just-pushed withdrawal.
A missing or unreadable file fails the job. `tools/publish-claude-code-ok.ps1` writes each of its
versions as a `withdrawn:` line and drops it from `ok:`, also when a downloaded list still names
it as passed or the check passes it again: no failed or older download can bring it back. A line
of the file that is not a version fails the publish. Switch stops installing the version at once
(an install always asks the address first), never offers it to put back, and stops counting it
within three hours (a remembered answer); the Forgejo mirror takes the new file within 15
minutes. It is a file of its own, not a key of `claude-switch-update.txt`: the family's
grammar `mdshared_app::update` refuses unknown keys, and that file is fixed per release while the
passed versions change on their own schedule.

Where (decided 2026-12-02): an asset of the newest release, so it sits beside `claude-switch-update.txt` under one
base address, `https://github.com/<owner>/claude-switch/releases/latest/download/`, readable
without credentials (the repository is public). The workflow's job `publish` runs only for a
whole, recorded `ok`. Only after it succeeds can `remember` save the `ok` marker, so a failed
publish cannot make the next check skip that version. A whole mismatch is remembered without
publishing, and only while the release checked is still the newest (review round 2): a mismatch
found with the release before, whose reader the new release may have fixed, is checked again on
the next run. A partial run (`only`) does neither.

**What is checked is what released copies run** (decided 2026-12-03, review B1). The list is read
by every released Switch, so a run that may publish checks out the newest release's tag (the first
job reads `releases/latest`): the daily run and one started by hand from `main`. Its steps then run
that tag's recorder and scripts, so a change to how the workflow calls them reaches the daily run
once it is released. A run started with the input `ref` (a branch, tag or commit, e.g. `main` to
try a fix before releasing it), or from another branch, checks that code, publishes nothing and
writes no marker. `publish` adds the version to the checked tag's list (`-Tag`), and only while
that tag is still the newest release, looked at before the upload and again after it: a release
that became the newest meanwhile fails the step, no marker is written, and the next run checks the
version with the new release (review round 2: its carry may have read the lists before this
upload). After releasing a fix for a
version marked as a mismatch, start the workflow by hand from `main` (the daily run skips a marked
version).

The compatibility publisher,
the release workflow's carry job (onto the new release) and the withdrawals workflow all
run `tools/publish-claude-code-ok.ps1`: it lists the assets of the target release and of the five
releases before it (GitHub's release API), downloads the file from each that has it,
joins their versions with the passed one (newest 20), applies the withdrawals file and uploads the
result to the target (`--clobber`). When the target's list already says the same (its `updated:`
date aside) nothing is uploaded: an upload with `--clobber` deletes the file before it uploads it
again, and for that moment `releases/latest/download/` has none (the second carry below, right
after the release became the newest, usually has nothing new). The release workflow publishes a
new release as not the newest (`make_latest: false`) and makes it the newest (`gh release edit --latest`) only after its carry
job has put the list on it (review B3): until then `releases/latest/download/` stays on the release
before, so it never names an exe still uploading, nor lacks `claude-code-ok.txt`. A carry that
fails leaves the release before as the newest (Switch is offered nothing new) until the job is run
again. `make_latest: false` goes only with a release not published yet: when the job `release`
is run again (after `carry` made the release the newest) it sends no `make_latest`, so the action's
update leaves the release the newest; a release that cannot be looked up stops that job before
anything is published. The newest moves only forwards: a run of the job for an older release (run again later)
leaves a release with a greater version the newest. Right after the change the job carries the
lists on once more, so a compatibility pass published on the release before while the first carry
ran is on the new one too; a publish that finds the new release the newest after its own upload
fails instead (above), so between them no pass is lost with its version marked as checked. A release that lists the file but whose download fails stops
the publish with nothing uploaded (the job fails visibly): a list is never taken for a missing
one. A downloaded file that does not read as the grammar is left out of the join, with a warning.

Publishers do not share an Actions concurrency group: a third arrival could cancel a pending
pass or withdrawal. Each merge records the target assets' IDs and update times. Just before
replacing the list it uploads the merged bytes as `claude-code-ok.pending.txt` **without**
`--clobber`. Only one publisher can own that name on a release. While holding it, the publisher
checks the IDs and times again; a change means it releases the pending asset and retries from
fresh inputs. Five unsuccessful attempts fail the job. The pending copy also survives an
interruption between `--clobber` deleting the old list and uploading the new one. A later run
checks the owning Actions attempt is complete, renames its pending copy to a recovery asset, and
merges that copy with the latest withdrawals. Only `uploaded` assets have bytes to merge.
An abandoned `starter` pending or recovery asset is deleted rather than recovered, and a starter
holding the public name is replaced under the reservation. Temporary assets are removed by ID after success.
A local publisher's `starter` reservation is left alone until it is more than ten minutes old.
A publisher that fails to upload its own reservation removes its own `starter` before retrying.
If a **local** publish was forcibly terminated after its reservation was uploaded, confirm it has stopped and rename its pending
asset to `claude-code-ok.recover-<numeric asset ID>.txt` before running the withdrawals workflow.

A release asset needs no credentials and no write access to the code, and stands beside `claude-switch-update.txt`;
the options rejected for it are in
[DESIGN-HISTORY.md](DESIGN-HISTORY.md#where-the-list-of-checked-claude-code-versions-is-published). For the owner's Forgejo a workflow there mirrors the update files
(`tools/forgejo-mirror/`); this repository does not push there.

### At the start (`switch_update.rs`, `cc_update.rs`)

Switch checks its own version first, then checks Claude Code, then reopens tabs. Only the window
that holds the handover channel can update Switch. Every window notes its executable (the file and
its identity) at its start, so a second window that takes over the channel later (its first window
closed) can check on demand (Settings, About; the automatic check runs at a start), and one whose
file was replaced meanwhile says the executable changed instead of installing over it. The app
check is on by default.
Settings › Claude Code › Updates and About can check on demand.

Switch reads `<base>/claude-switch-update.txt` over HTTPS with a five-second limit. The release
publishes this toolkit manifest. It names the version and, for each platform,
the tagged asset's URL, its SHA-256 and its size. Only newer versions qualify. A stable build accepts
stable updates. The manifest can come from the Forgejo mirror. Each platform takes one asset (`ASSET`
in `switch_update.rs`): `claude-switch.exe` on Windows, `claude-switch-x86_64.AppImage` on Linux,
`claude-switch-macos-aarch64.zip` or `-x86_64.zip` on macOS (the whole `.app` is swapped there), at
most 128 MiB. Its URL must match
`https://github.com/Kaan88/claude-switch/releases/download/v{version}/<asset>`
exactly, using the version in the manifest. A mismatch fails the check. The file names below are
Windows'.

Once the app check returns, the executable downloads in the background and Claude Code's check
can start. The toolkit keeps the download in memory under the size limit, checks its exact size
and SHA-256, and syncs the verified file to `claude-switch.exe.new` before swapping it in.
The running executable moves to `claude-switch.exe.old` and keeps running. The toolkit cleans
up the stage on failure and removes the retired file when no process uses it. A failed install
(an unwritable folder, a `.old` copy still running in another window) shows a notice and is
remembered beside Switch's settings (`claude-switch-update-failed.json`: the version, the reason
and the time; review B4): for a day the automatic check at the start does not download that
version again, and Settings › Claude Code › Updates and About say why and when it is tried again;
a newer version, Check for updates, or a day later tries again, and a later install that works
forgets it. An install stopped because the executable changed is not remembered. A failed check
or download is not remembered either (the next start tries again). A failed automatic check (often
only offline) is said in the Settings and About row, not as a notice; the automatic check skips a
folder address without a word, and an http one with a line in the Settings row (only an https
address can serve the app's manifest). The installer registers a fixed display name.
The swap keeps the uninstall entry and shortcuts in place and updates the matching entry's
display version, and its `MajorVersion` and `MinorVersion` where the installer wrote them. Only
the executable is replaced: `THIRD-PARTY-NOTICES`, the licence and the icon in the install folder
stay as the installer left them, and the release's own `THIRD-PARTY-NOTICES` asset is the one that
counts for the running version.

The next launch uses the new executable. **Restart to update** is also available once it is
ready. The restart waits for running tabs and background work to finish (a Compact dialog's
job too: the restart does not cancel it) and requires the usual
safe saves of the tabs, drafts and window layout. The new process waits for the old window's
handover channel to close and reopens the saved tabs once using the normal restore flow. It is
started with `--restarted` and, when this window was started with `--theme light|dark`, the same
`--theme` (review B9).

**A window older than its file** (review B7). After the swap the window runs on as the old version
while `claude-switch.exe` is the new one, and Claude Code runs the installed file for
`/switch-compact` and for the rollover hooks. Decided (2026-12-03), the least risky way:
- A handover request over the channel starts with its protocol version (`REQUEST_VERSION`,
  `compact_cli.rs`; the notices of a background handover have their own); the window acts only on
  its own version and refuses any other `claude-switch-handover-*` with a notice that says which
  way: a newer one (Switch was updated while the window was open: reopen it) or an older one (a
  command or background handover started before the update: run it again); a kind of request the
  window does not know counts as newer, and one whose version is not a number says neither (it
  asks to run it again, and to reopen Switch if it is refused again). A handover the command saved is offered at the next
  start. The version is raised whenever the request, or what the window reads of what
  the command wrote, changes meaning; an unchanged protocol means the two versions agree, so a
  window is not made useless by a newer file it has not restarted into.
- The rollover hooks stay on the installed path: the hooks file is shared by every window's tabs,
  and a path to the running `.old` copy would break the hooks of the newer window's tabs and
  vanish when the old window ends. Their contract is the hint files (`rollover_hook.rs`), kept
  readable both ways across versions (a hook already reads a plain percentage from an older
  release); a change of their meaning takes a new file extension, which an older or newer hook
  then ignores.
- Rejected: refusing every request from a different app version (after each background update,
  `/switch-compact` would fail in every open window until it restarts), and the old window giving
  its tabs the `.old` path.

1. The Claude Code lookup runs on a job once the app check above has returned, or at once when
   that does not run (it used to start while the sessions were scanned). It reads
   `<base>/claude-code-ok.txt`, one GET through the toolkit's
   updater download (`mdshared_fetch::fetch_file`: https only, user agent `claude-switch`, no
   cookies, credentials or referrer, redirects followed by hand and never down to http, 16 KiB at
   most), limited to 5 s, which covers only the lookup: the limit ends the moment the list is
   known, read now or remembered, and "did not answer within 5 seconds" is said only of the
   address. A base that is a folder (a mirror, the tests) is read as a file. Beside it,
   `claude --version` of the `claude.exe` the tabs start (the first on the PATH; when
   `~/.local/bin` is not on the PATH, the native `claude.exe` read directly), no window, ended
   after 15 s; its output is read on a thread and not to its end (another process started at the
   same moment can inherit the pipe and hold it open). When the window gives up (the limit, or the
   version and a second ask past theirs), it sets the lookup's cancel flag: from then on the lookup
   asks nothing more, looks at no process and writes nothing. The lookup only reads: it never
   changes Claude Code's files. Whether a native Claude Code runs is looked at on that thread too,
   only when an install is due.
2. The answer is remembered in `claude-code-ok.json` beside Switch's settings: the base, the time
   and the versions, and the installed version with the program's path, size and time. A start
   within three hours of a lookup from the same base asks nothing when the remembered list has
   nothing newer than the installed version, and a program file that has not changed is not run
   again, so most starts do not wait at all. A remembered list never leads to an install by
   itself: the installer asks the address again just before starting, even if the lookup read it
   moments ago. If the list cannot be read or the version no longer counts, the tabs open on the
   installed version. A lookup that waited for a dialog is discarded if updates are now off or
   the configured address differs from the one that answered.
3. Until the lookup ends, the tabs wait: `restore_tabs_if_always` does nothing, and Reopen and New
   session (`begin_tab_restore`, `ask_new_session`, so the button, Ctrl+N, the palette and a
   notification alike) are queued and carried out after it, the tabs first, then New session: it
   waits while the tabs are being reopened or a question of theirs is open, and while anything is
   over the window (a dialog, the palette, a menu, a picture), and opens once, then. No timer polls
   for it: it is looked at after each input event and finished job, where a dialog closes. A
   bar where the tabs appear says "Checking for a checked Claude Code update… 4 s" and what opens
   after it. Opening a session from the list is not held (it is not a start-up action). A
   handover request from another process (`claude-switch compact --open`, `/switch-compact`) is
   not held by the lookup, nor while the install waits for a dialog to close (`Ready`, which lasts
   as long as the dialog): only while the installer, with the checks right around it, or the
   put-back of a kept version changes the program (`CcUpdate::changes_program`; review B6: a new
   tab would start `claude.exe` under it). It is held without taking its ticket
   (`handover_pipe::Held`, which marks the ticket held) and opened once the installer has ended;
   when the caller's wait (30 s) runs out first, the caller is told that Claude Code is being
   updated, that the handover was not opened and that the saved handover is kept, and the window
   drops it. A held request keeps the channel's one instance busy meanwhile. A tab opened from a
   request while the install waits for its dialog makes the install's last running check skip
   the install (said in a notice).
4. The newest passed version is taken only when it is newer than the installed one (never a
   downgrade; an installed version newer than every passed one stays, and Settings says so). It
   is installed only into the native install: when the `claude.exe` first on the PATH is not the
   same file as `~/.local/bin/claude.exe` (an npm or other copy), nothing is installed, and this
   is said once (remembered with the program's path). Then, if a Claude Code of the native install
   runs anywhere (a `claude.exe` that is the same file as either program, by file identity, or
   lies under `~/.local/share/claude/versions` by its canonical path; the desktop app and its own
   Claude Code, also named `claude.exe`, run from elsewhere and do not count; one whose file
   cannot be read counts), nothing is installed and a notice says why. Else, once no dialog is
   open, `claude install <version>` runs (exactly that version, the native installer, no window),
   in a progress window: the version from and to, a moving bar, the time and the installer's last
   line, and "Skip this time" (neither Enter nor Escape). The running check is made again right
   before the installer starts (the installer says nothing of when its download ends, so it
   cannot be made later). The installer runs in a Windows job object: started suspended, put in
   the job, then let go, so every process it starts is in the job, and Skip ends the whole job; an
   installer none of whose threads could be let go is ended at once and counts as failed.
   Skip is offered only until the program's file changes (the installer renames it aside and puts
   the new one in its place): from then on the window says the step cannot be skipped and the
   install finishes. Skip and the change are one decision: the job's processes are held still
   (their threads suspended), then the file is looked at; unchanged, the job is ended, else they go
   on and the Skip is refused. A program whose file changed between the start's check and the
   installer's start (Claude Code updated itself meanwhile) is not installed over: that could be a
   downgrade; the next start checks again. A failure to follow the installer ends its job too. Its output is read on threads that are not waited for longer than 2 s after
   it ends (a process it left may hold the pipes). After the installer, `claude --version` must
   say the version, or it counts as failed.
   **A missing or broken program** (decided 2026-12-02: no automatic repair; replacing
   `claude.exe` without the owner's say is too risky). Switch never renames, moves or replaces
   `~/.local/bin/claude.exe` by itself. Only when it is **missing** (none on the PATH, none in
   `~/.local/bin`, the versions folder there) does the start show a notice with the button "Put
   back Claude Code <v>" and the reinstall command as text (`irm https://claude.ai/install.ps1 |
   iex`). <v> is the newest version kept in the versions folder that the list read from the
   address now names as passed (for this the address is asked even with a remembered answer);
   only when it cannot be asked, the remembered list from the same address; never one the list no
   longer names or names as withdrawn. The button, on a job: nothing of the native install may
   run, the program must still be missing, the list is read again from the address and must
   still count <v> (a read that fails puts nothing back), the kept copy is copied beside the
   program and must answer `--version` with <v>, then it is hard-linked into place, which fails
   rather than replace a program that came meanwhile; anything failing leaves the folder as it was
   (the trial copy removed) and the notice says why with the reinstall command. A program that is
   there but whose `--version` fails or does not answer in time is only said, once for that file
   (its path, size and time remembered), with the reinstall command; nothing is changed. These
   notices are shown whatever the lookup of the list came to.
5. Then the tabs open. A notice names the version taken ("Claude Code 2.1.335 is installed (was
   2.1.333): the compatibility check passed it."). No network, a timeout, a list that does not
   read, a failed install or an unreadable version: the tabs open on the installed version and one
   notice says why. The update's notices never replace one another or another notice unread: one
   shown while another is open waits until it is closed, and is shown when the bar is closed (no
   timer runs for it meanwhile). Settings › Claude Code › Updates shows the installed and newest checked
   version and what this start's check came to.

Not in the demo, not in a second window (the first one checks; its tabs would hold the file
anyway), and not with the setting off (below). Settings › Claude Code › Updates: "Update Claude
Code to the newest tested version" (on by default) and the address, one base for both files (default
`https://github.com/Kaan88/claude-switch/releases/latest/download`; an `https` address without
user, query or fragment, or a full folder path); the address is kept as typed and saved only by
Save, so typing does no work, and it is read at the next start. Plain `http` is refused (the
toolkit's download is https only): a Forgejo without TLS can be mirrored to a folder instead. The
owner's Forgejo mirror (`tools/forgejo-mirror/`) is entered as its raw branch address,
`https://git.kweb.ovh/<owner>/claude-switch-updates/raw/branch/main/`; a trailing slash is dropped
and the file is read beside it.

### With the start-up update off: the installed version (decided 2026-12-09)

The owner may run a Claude Code of their own instead of only passed versions: a newer one waited
days (2.1.337 to 2.1.339) on a check that failed for reasons of its own. With the start-up update
off (`updates.claudeCode` false; help: "Your installed version; an unchecked one is warned about,
never blocked."), nothing is installed and nothing waits: the tabs, Reopen and New session go at
once. Switch runs the installed system `claude` by default. If Switch's own copy is selected,
the private launch rules below apply.
The same lookup still runs, on a job in the background and only reading (`lookup::Ask::install`
false: a remembered list is not asked again for an install, and no running Claude Code is looked
for), so the installed version, the passed versions, the tabs' tips and Settings stay known; a
failure of it is said only in Settings' row. When the installed version, or the version a tab
runs, is not one the check passed (or was withdrawn), older ones included, one notice says that
Switch's screens were not checked against it and that nothing is blocked, **once per version**:
the versions said are remembered in `claude-code-ok.json` (`uncheckedSaid`), so neither another
start nor another window says it again. Nothing is said while no list is known (never read, the
address not answering): whether it passed is not known then. It is not said while the start's
lookup still runs (the lookup rewrites that file; its end says it). JSON mode is not refused for
an unchecked or withdrawn version (only one that reports no version); this follows the switch at
once, also when another window's save brings it in. The tabs' "newer than the checked" warning
of the update's mode is replaced by this notice.

Rejected: a choice of two ("Passed versions only" or "Keep the installed version") in place of
the switch: the owner kept the switch, as it says the same. Rejected: a pinned version to hold (Switch would have to install or protect it; keeping what is
installed and switching Claude Code's own updater off, below, does the same without Switch
changing the program).

### Switch's own checked copy (`cc_update/own.rs`; the owner's idea of 2026-12-09)

Settings › Claude Code › Updates › "Run the tabs on Switch's own copy" (`updates.ownCopy`) is
**off by default**. When selected, new Claude tabs require the checked copy in
`<settings folder>/claude-code` (`%APPDATA%\claude-switch\claude-code` on Windows).
The startup update can create this copy even when Claude Code is absent from the system.

- **Native installer findings.** `claude install --help` accepts a target (stable, latest, or
  a version) and `--force`. It exposes no destination or shell-integration option.
  [Anthropic's installation guide](https://code.claude.com/docs/en/troubleshoot-install#verify-your-path)
  gives the launcher paths as `~/.local/bin/claude` on macOS/Linux and
  `%USERPROFILE%\.local\bin\claude.exe` on Windows. It says the installer reports when PATH
  needs updating and leaves those changes to the user. The official
  [PowerShell bootstrap](https://claude.ai/install.ps1) downloads to
  `%USERPROFILE%\.claude\downloads` and the [shell bootstrap](https://claude.ai/install.sh)
  uses `$HOME/.claude/downloads`. Both verify the bootstrap binary against a release manifest
  and call its `install` command for launcher and shell integration. The help and documentation
  give no supported way to redirect that command's installer writes or guarantee profile and
  registry isolation with `HOME`, `USERPROFILE` or XDG overrides. No install was run to test
  those overrides.
- **Download and activation.** Switch fetches the exact passed version over HTTPS from
  `downloads.claude.ai/claude-code-releases`, using the platform asset and SHA-256 in Anthropic's
  versioned `manifest.json`. Before reading checksums, Switch verifies the detached
  `manifest.json.sig` with ring. Anthropic distributes an armored OpenPGP v4 binary-document
  signature using RSA-4096 and SHA-512. Switch pins the public key bytes from
  [Anthropic's key file](https://downloads.claude.ai/keys/claude-code.asc) against fingerprint
  `31DD DE24 DDFA B679 F42D 7BD2 BAA9 29FF 1A7E CACE` from the
  [signature verification guide](https://code.claude.com/docs/en/setup#verify-the-manifest-signature).
  Malformed hashed subpackets, unsupported critical types and an issuer fingerprint that
  differs from the pin stop verification. A missing, unsupported or invalid signature stops
  the download. Switch streams the asset into a staging folder under
  `claude-code/versions`, saves the signed manifest beside it, checks its size and SHA-256, then requires the staged program to exit
  successfully and report the expected version to `--version`. The probe uses the release folder
  for its home, config and temporary files and turns off self-updates. The OS and architecture must have a recognized Windows,
  macOS or Linux asset.
- **Publication.** After verifying the staged binary, Switch checks again that the version counts
  and atomically renames the new `active.json` over the old one. This file names the active release
  and the previous good release. Failure or cancellation before publication discards staging.
  Publication requires the same active record that the job started with, so overlapping jobs
  cannot replace a newer selection. The job fixes the mode, target and update address before
  lookup. Changes to the Claude Code update settings cancel the pending update, even if changed
  back while that lookup runs. The system launcher restore checks the same settings before
  making its trial copy and again before linking it into place. Startup cleanup takes the
  install lock and retries removal of orphaned releases while retaining the active release,
  previous release and releases in use. Cleanup runs outside the compatibility lookup's
  deadline. The installer holds the lock from staging through publication.
- **Launching.** Terminal and JSON tabs, reopened tabs, handovers and other Claude Code calls
  resolve the same private release. Private-copy selection, `active.json` and file metadata reads
  run on a background worker rather than the window thread (`cc_update/own.rs`, `cc_follow_own`,
  and the startup lookup worker), so an unresponsive redirected settings folder cannot stall
  startup or opening a tab. When the active copy is missing or broken and reinstalling is
  unavailable (for example offline or with startup updates off), Switch offers the previous
  private release recorded in `active.json` only if it is not withdrawn and passes the same
  signed-manifest, SHA-256 and `--version` verification; otherwise the launch stops with a reason
  and reinstall instructions. An unsupported platform also stops the launch with a reason. Only a
  release selected by `active.json` counts, so the old private installer layout requires a fresh
  startup install. With startup updates off, the existing checked copy remains selected. Switch
  resolves the binary and its environment—and acquires the launch-time resume reservation—when a
  deferred JSON tab starts rather than while it waits hidden. Workers authenticate
  the stored manifest and hash the installed executable before the version probe. Switch reuses the
  result while the executable and proof files match their verified identities, sizes and timestamps,
  including filesystem change time. Verification is bound to process creation (`SpawnGuard`): on
  Windows, Switch keeps the verified executable open with `FILE_SHARE_READ` (denying writes,
  deletes and renames) and locks its three release directories without `FILE_SHARE_DELETE` from
  the final check through `CreateProcessW` (in `Probe::run`, `Term::spawn_launch`, `spawn_stream`,
  `run_checked`, `run_unseen` and headless calls); on Linux, Switch holds an
  `O_NOFOLLOW | O_CLOEXEC` file descriptor and executes ELF binaries through `/proc/self/fd/<fd>`
  across every launch mode (`read_own_version`, `Child::spawn`, `run_checked`, `run_unseen`,
  `Term::spawn_launch` and headless calls); on macOS and any Unix path where `/proc/self/fd` cannot
  be executed (such as scripts), Switch copies the pinned descriptor into a fresh private `0700`
  directory, locks permissions to `0500`, re-hashes the snapshot against the verified SHA-256 and
  size, and executes that snapshot (refusing the launch if pinning fails). Each launch selects its
  checked copy once and carries the verified selection through preparation to spawn (with
  `guard_spawn` re-checking identity and withdrawals at spawn); callers that need async selection
  defer and resume their pending request when verification finishes. Withdrawals in
  `claude-code-ok.json` are checked on disk before every positive JSON-mode decision and merged
  monotonically under the file lock when another window writes updates.
  Existing copies without the signed files need reinstalling. Terminal restore keeps its pending
  row until the selection and probe worker finishes, and a failed reopen leaves the saved tab
  available for retry.
  Switch starts this copy with `DISABLE_AUTOUPDATER=1`, including headless requests, and leaves the system installation, shell profiles
  and persistent PATH alone.

### The version each tab runs, and Claude Code's own updater

Claude Code writes its version into its record of a running session (`<config
folder>/sessions/<pid>.json`, `"version"`). `running::scan` reads `"version"` together with the
session id into `Running::version`, and `cc_update/versions.rs` takes each tab's version from that
already-read record rather than re-reading or caching by pid alone (so pid reuse never credits one
session's version to another tab). The tab's tip ends with
"Claude Code 2.1.333", or "Claude Code 2.1.340, newer than the checked 2.1.335"; Settings › Claude
Code › Updates lists the versions the open tabs run; and a tab on a version newer than the newest
passed one (Claude Code updated itself, or by hand) gets one warning per version and run: Chat may
misread its screens.

"Claude Code updates off" on the same page writes only `env.DISABLE_AUTOUPDATER` (`"1"`; off
again removes the key and leaves `env`) in `settings.json`
(`claude_switch_core::settings_sync::updater`). The native installer ignores `.claude.json`'s old
`autoUpdates: false`, which is why the owner's Claude Code updated itself on 2026-12-02. Under the
settings sync's turn and lock: a sync first (an account's change since the last one is brought in,
and nothing is written when an account could not be read), then the master and every account that
keeps settings of its own are edited, each replaced file backed up first, a byte-order mark kept,
a file that already says it (any value but empty, `0` or `false`) not written at all; then a sync
gives the master's file to the accounts that share. A file that is not a JSON object, or whose
`env` is not one, is left alone and named. The switch shows on when every readable account says
it. Switch never writes `autoUpdatesChannel`; the sync copies whole files, so a key taken out of
one account (not the master) goes from all, and taken out of every file by hand the master's file
wins (tests in `updater.rs`).

## Recent sessions and local marks

Recent is the default. It sorts sessions across folders by activity, newest first, with local
calendar headings: Today, Yesterday, This week (Monday onward), Earlier this month and Older.
It uses the current local offset for the comparison; historical daylight-saving transitions
are not resolved separately. See [Session organization](#session-organization) for the alternate modes.
Only the visible rows and sticky heading are drawn. Mode and Show hidden are config preferences.
Sessions of the native agent are in the same list, search, quick switcher and details, with a "Native"
badge; see [Native agent](NATIVE-AGENT.md), "Sessions list, details, handover, and Scout icon".

Rows show the latest `last-prompt` record (`lastPrompt`) or real user message found in the
bounded transcript tail, including a human message delivered from Claude Code's queue.

**Search** (the box above the list, `list/search.rs`) and the quick switcher share one matcher.
The search splits into words and `"quoted phrases"`; every word must match somewhere in the
session, case aside (Unicode case folding). Long texts (the original title, the last prompt and
the path) match a word only where one of their words, or a camelCase part of one, begins with it
("server" in "HTTPServer" too, but not "fs" in "PDFs" or "ses" in "OSes"), or begins a run of
whole words with the separators dropped ("turkishsub" for "Turkish subtitle"; a one-letter word does not
join, and a search word with a single letter or digit, such as `c++`, is never taken as such a
run). Quotes and brackets around a typed word (`'turkish'`, `` `parser` ``, curly quotes,
`(draft)`) and sentence punctuation after it (`parser.`, `B,`) are not looked for. A search word
that then begins with `. # - @ $ ~ / \ +`, a symbol or an emoji (`.env`, `#42`, `--resume`) matches
as written, anywhere, after a path's start (`~/`, `./`, `../`) is dropped and with either slash
matching either; so does a word with no letter or digit at all (`&` in "R & D", `=>`); other
punctuation in front (`_private`) reaches the letters after it.
Short labels (the local name, the folder name, the branch, the
topic and, where the list groups by project, the project name) take those and also the toolkit's
fuzzy match for ordinary words (never for a literal such as `.env`), but only one whose runs of
consecutive matched letters each begin a word or are at
least three letters long ("tdk" for "turkish-dub-kit", "claudeswitch" for "claude-switch"), so
letters scattered through a long text never count. A phrase matches as a substring, runs of
whitespace as one space. A word or phrase may be limited to a field: `title:` (the local name or
the original title), `name:` (the local name only), `folder:` or `in:` (the folder name or path),
`prompt:` (the last prompt), `branch:`; keys in any case, combinable with plain words
(`turkish prompt:"fix the parser"`). A space after the colon is allowed (`title: turkish`): the
next word is the filter's unless it is a filter itself. A filter with nothing after it is ignored, and an unknown
`key:` is an ordinary word. A search with no word left (`in:` before its first letter, `title:""`,
a lone `"`) is no search: the list and the quick switcher show what an empty box shows, archived
sessions left out, threads and groups folded as before. Lowercasing `İ` gives `i` and a combining
dot; the dot is dropped, so "istanbul" finds "İstanbul" and "İSTANBUL". The last prompt is read
only for a word that matched nothing else. The box's tooltip lists the filters.

While the box has text, a row of field chips (All, Title, Name, Folder, Prompt, Branch;
`list/field_chips.rs`) shows under the filter chips, drawn and scaled to the column like them;
the list moves down by the row and is unchanged without a search. A picked chip limits the words
typed without a prefix to its field, as if each had its prefix. A typed prefix lights its chip
when every word has that one prefix (`title:` alone counts while its word is being typed); picking
a chip rewrites every typed prefix to its own, mixed ones too (Folder writes `in:`), and All drops
every prefix, so the box and the chips agree and the picked chip lights; otherwise the picked chip
stays lit. No chip is lit while the typed prefixes disagree with each other or with the picked chip
(`prompt:x y` with Title picked), since no one chip then says where the words match; Alt+Left or
Alt+Right then picks All, dropping them. Emptying the box forgets the chip.
Alt+Left and Alt+Right in the box step through the chips; each chip has a tooltip naming its
prefix.

A session id is matched apart from the words: the whole id or a prefix of at least eight hex
digits, alone, or after `--resume` in a pasted line (`claude --resume <id>`), which ranks that
session first; in the Sessions list it goes into a first group, "Session id", also when hidden,
archived or a worker's (with the All or Hidden filter), its row showing that state as usual.
Matches rank by where each word matched, summed over the words: the whole local name or title
first, then words of the name or title, a fuzzy name, the folder, branch, topic or project, the
path, the prompt; recency breaks ties. The quick switcher lists in that order; the Sessions list
keeps its groups (date, folder, project, thread or topic) and orders each group's rows that way
(a thread's rows stay newest first; threads come in the order of their best match).
Search by meaning adds sessions that matched no word after all of them, and stays out of a search
with a filter. When the search finds nothing, the empty list offers **Search in conversations**
(also Enter in the box), which opens In conversations with the same text. Opening from the
switcher uses the existing resume checks, and Ctrl+Enter opens the other-account menu.

The Waiting filter is a hint, not a process signal. A live session is waiting if its newest
meaningful record is an assistant end-of-turn message, or assistant text without an explicit
stop reason or tool call. A tool call, a tool result or a newer user prompt is not waiting.
Sidechains, metadata and summaries do not count. The heuristic can mistake streamed assistant
text for a finished turn, cannot detect approvals or stalls before a line is written, and can
miss turns whose meaningful records are beyond the bounded tail. Running sessions and the
selected transcript are checked for changes in the background; Refresh and returning focus
also rescan the index.

Local names, pins, per-session and per-folder hiding, and last-seen transcript timestamps live
in `marks.json` beside `config.json`. A session made by a handover, copy or branch also has
`givenName`: the name if the user gave it, empty or missing if he did not. A linked session's name
from an earlier version has no such record, so it counts as suggested until the user renames it. The
field decides only what notifications show. The file is replaced atomically, with unknown keys kept;
the app leaves a damaged marks file alone. Two windows may both write it: under the file's lock, a
save that finds the file changed since this window read it applies only this window's own changes,
per session or folder and field, onto the file as it is now, and the window then has the other's
changes too. Last-seen times take the later value, the missing-since stamp the earlier, and the
transcript path the one on disk; a session one window pruned stays pruned when the other only
updated those (its next scan marks it afresh), so an entry is never left empty. An empty (null)
entry an earlier version wrote is dropped on load. Only a field both changed differently (two names for the same
session, say) refuses the save with a notice naming it; the other window's value is kept, nothing
else from that save is written, and the next change saves normally. No restart is needed. Showing details or a tab clears Unseen for its
known transcript version. Remembered session marks expire only after the transcript has been
observed missing for at least 90 days. Hiding is reversible from Undo or Show hidden; it never
deletes a folder or changes a transcript. A blank local name restores the transcript title.

**Suggest names is opt-in.** It sends the first real prompt and up to the last three real prompts
from each chosen session (at most 500 characters per prompt) to Claude and uses a little of
the selected worker account's usage. The batch asks first, then takes at most 20 unnamed,
non-hidden sessions from the last seven days. The CLI runs headlessly with Haiku, in an empty
temporary folder, with session persistence disabled. Projects belonging to those temporary
folders are never indexed, even with tool sessions shown. You can cancel a run; each suggestion
must be accepted or edited before it is stored locally.
This is the additional process the core can start. For naming, the worker-account setting
uses the app's current account for Same, the next account for Other, or the configured account.

## Inside conversations

**In conversations** (Ctrl+Shift+F in Sessions) is separate from the list's search. After a
220 ms typing pause, the worker scans the indexed transcripts newest first. It searches case-insensitive
literal terms in any order on one decoded text line. Either slash matches either, but excerpts
show the original slash. The dot lowercasing `İ` leaves is dropped, as in the list, so
"istanbul" finds "İstanbul". The scan skips metadata, sidechains, thinking, tool outputs and
pictures. It streams up to three highlighted excerpts per session and reports the remaining
count when that file finishes. The list still honors visibility and status filters. Escape, clearing
the field, or switching modes cancels the scan; there is no persistent index.
The search takes the list's `title:`, `name:`, `folder:`/`in:` and `branch:` filters to pick which
sessions are scanned, matched as in the list; the other words (a `prompt:` word among them, since
the conversation holds the prompts) are the terms, so `in:cornell caustica` scans only sessions in
a folder matching "cornell" for "caustica". A folder filter stays a filter with or without a
space after the colon. Without a separate search word, spaced `title:`, `name:` and `branch:`
values are looked for instead (`name: code-review` searches for "code-review"). With no search
words, nothing is scanned: the status asks for a word only if there is a filter with a value,
and otherwise shows the empty-box message.

The field chips show here too without Prompt. A chip lights when the filter prefixes all name
its field; a prefix whose value is being searched for instead does not count. Picking a chip
rewrites the prefixes, mixed ones too, and joins the values to the colons so they become
filters. If there is no prefix to rewrite, the chip adds its prefix at the end for the value
to type (closing an open `"` first). All drops the prefixes, the words becoming terms.
Switching from the list keeps the box's text, but only a folder limit carries over as a filter:
a Folder chip picked in the list becomes
the `in:` prefix of each word typed without one, and a typed `in:` or `folder:` stays. Any other
chip, and a typed `title:`, `name:` or `branch:`, leaves its words plain, so they are what the
conversations are searched for, as the button says. The scanner reads in
64 KiB chunks, checks the top-level type before JSON parsing, and uses the transcript reader's
48 MiB record cap. Incomplete and oversized records are skipped. A record too complex to decode
counts the file as unreadable, but later replies in the file are still searched. Human prompts
delivered during a running turn and text inside Claude Code's paste markers are searchable too.
A highlight that runs off the end of an excerpt still covers the part on screen.

**Conversation size** reads only the selected session on a worker. It counts user prompt records,
tool calls (unique by tool ID when present), picture blocks including tool-result pictures, and
subagent transcript files. The latest assistant record's `message.usage` supplies **Context now**:
input plus cache-read and cache-creation input. **Output so far** sums the latest reported output
for each assistant message ID. Missing fields are optional; absent context uses visible conversation
characters / 4, and messages missing output contribute their visible assistant characters / 4.
An estimate is marked **about**. Results are cached in memory by path, file size and modification
time, also invalidated when the subagent directory's modification time changes. A growing
transcript is counted again at most every 30 s and only while the details panel is on screen; the
counts shown stay meanwhile, and a count that raced an append keeps them (2026-12-01; a count
reads the whole file, 0.5 to 1.5 s on 120 to 167 MB, and was restarted every 5 s while it grew). Demo uses synthetic
JSONL without touching the listed paths.
`--demo --demo-search "width splitter"` opens the Sessions tab with an example search.

## Window placement and reopening terminal tabs

The window saves the normal placement and maximized bit in `window.ini` via the toolkit’s
Windows placement capture. Restore keeps a rectangle when any one connected work area shows
at least 100 × 100 physical pixels of it. Otherwise it centers the normal rectangle in the
primary work area, shrinking it to fit if needed, then reapplies the maximized bit.

On a confirmed exit, `terminal-tabs.json` is atomically replaced with session UUIDs, account
slugs, launch folders and active flags, in strip order. Shell and sign-in tabs never enter the
snapshot; neither local tab labels nor terminal contents are saved. For a new or forked tab,
identity must match the PTY’s live CLI process (or its immediate npm shim child), account and
folder. Ambiguous or unavailable identities are not guessed. Ask is the default; Always
starts the batch after the first scan, Never clears the snapshot. An offer that was not answered
survives the exit: it is saved again beside the tabs open at the exit, each session once, until
it is reopened or dismissed (closing with a new tab open does not answer it), or was ignored too
often (below, "Keeping the offer small"). Only the window
holding the handover channel restores and saves the snapshot; a second window started meanwhile
neither restores it nor writes it on exit (unsent drafts stay in its private file), so the first
window's tabs survive whichever window closes first. The one exception is a second window that
closes after the first has gone: on exit it tries to claim the channel, and when it gets it (no
other window holds it) it is the last window, re-reads the snapshot the first one left and saves
its own tabs with the first window's beside them, its own first. Whether the first window closed
or ended without closing cannot be told from the channel, and the tabs of one that crashed a
moment ago must not be written over, so they are kept either way (`inherit_tab_restore`, the same
as when the second window runs on and takes the first one's place, below). It also reads the
owner's restore preference and takes in files left by other windows. Closing its last tab after
takeover updates the snapshot even if it now has no tabs of its own.

The snapshot and `window.ini` are also kept current while the window runs, so a frozen PC or a
killed process reopens the tabs of that run, not those of the run before
(`resume_tabs_autosave.rs`). Before returning from a key, text, press or release action, Switch
checks the tab snapshot and commits changed rows, including drafts. A second window does this
in its private file. Dismissing an offer commits the tabs still open in the same write.
An event that can change the other saved state (a finished background job such
as the running poll that learns a tab's session after `/clear`, a handover or a fork, a window
move) asks for a check 1.5 s later. This is a throttle, not a debounce: a check already due is
not moved back by later events, so continuous activity gives at most one check every 1.5 s. A
slow check every 10 s catches what came another way. A check encodes what would be saved and
writes only when that differs from what this window last wrote, so an idle window writes nothing.
It does not scan processes: the five-second running poll keeps each tab's identity, and a
tab whose live record is missing for the moment keeps the id it was opened with or last
verified as, so a save in that gap does not drop it. After `/clear` or `/fork` the tab's new
session counts as verified only once its transcript exists; until then the tab is saved as the
session it last had verified (`Tab::last_verified`), a conversation the user had in that tab, so
a crash in that gap reopens that conversation rather than losing the tab. A tab whose program has
ended stays in these saves as it was while it ran, for a minute after it ended
(`Term::ended_at`, set when the end is noticed): when Windows shuts down or restarts it ends the
programs in the tabs first, and a save in the moments before Switch itself is ended must not take
those tabs for closed ones. After that minute the tab leaves the saves made while the window runs
(the slow check sees it), unless its box still holds a draft or its terminal ended while the
Claude Code it started still runs. That last case (reported after 0.1.11: a new session's tab
never got its id, so Chat showed nothing and the saved tabs left it out) is found by the running
poll: a Claude tab whose terminal has ended but whose process is still a running `claude.exe`
(or the npm shim's `cmd.exe` or `node.exe`) in the process list, started within a minute of the
tab (a process id Windows gave to a newer program is not it), is identified from its live record
like a running one (`Tab::lost`), at every poll until its record is found, and kept in the saves
once its session is known. The window says so: that the process still runs and the session is
kept, or, while it is not known yet, that the tab is not saved until it is (and again once it is
found); closing the tab and reopening the session gives it a terminal again (the old console
cannot be attached again). When the process is gone the tab is no longer kept past the minute
any ended tab stays, and it is not looked at again. A lost tab without a session writes its line
to `tab-identity.log` at once; any other Claude tab still without a session a minute after it
started writes one line to
`tab-identity.log` beside config.json (its process's parent and image, account and folder, and
each running record with its process, account, folder, app and id; no conversation text), so
the next such report has evidence. A tab that ended hours ago does not stay in the file for the whole
run (the exit's own save, after its scan, still keeps only verified sessions). A resize
sends no move event, so a check that is due first reads the window's place again (not while the
window is minimized or hidden).

A new conversation has no session to resume until its first message is written. Such a tab is
saved, while the window runs and at the exit, when Chat's message box holds a draft (`"kind":
"new"` with the account, the folder and the draft; no id, so an older build skips the row).
Reopening it starts a new session in that folder as that account, as **New session** does, and
puts the draft back in the box. Nothing is sent. Without a draft there is nothing to keep. A new
conversation whose first message was just sent is saved once the running poll has verified its
session (up to a few seconds later). Only a tab that never had a session is such a row. A tab that
has one (opened with it, or last verified as it) but is not verified in the exit's save is saved
only when its box holds typed text: as a session row under that id with `"unverified": true` (rows
without the mark are verified, so "the exit keeps only verified sessions" holds for them).
Reopening resumes that session with the draft in its box; if the session is gone, the draft is
kept as a new conversation in its folder (below). It is never turned into a new-conversation row
at the exit itself, which would reopen as another conversation. The text an
in-place handover has staged in the box to send as the new session's first message is Switch's
own, not a draft (it is kept as a handover marked unopened) and is left out of the saved draft;
the user's unsent drafts waiting apart beside it are kept.

Typed text is never dropped silently when a row does not reopen. A row with a draft that could not
be reopened (the session is gone, the user cancelled the question, it runs elsewhere, a new
session could not be started) is kept with its draft: saved beside the open tabs, so the next
start offers it again, until it is reopened or the offer is dismissed, and the notice "Tabs not
reopened" says that its draft is kept. A session that is gone is kept as a new conversation in its
folder with the draft. A session that is already open in a tab gives its draft to that tab's box,
after what the box holds with a blank line between (files beside the attached ones); a box that
cannot take it (a send under way, shell mode) leaves the draft kept as a new conversation instead.
A tab that opens with no message box (no Chat pane) cannot take its draft either: it is kept as a
new conversation in the folder, and the notice says so.

The timed writes (temporary file, flush to disk, rename) run on a thread of their own, one
write at a time. A press or a release checkpoints at once and can wait for the disk; a typed key
does only when it opened, closed or moved a tab (from 0.1.10 every key in the message box wrote
and flushed the saved tabs before it was drawn, its draft having changed): text typed is saved
by the timed check, 1.5 s after it, so a crash loses at most that much typing. A check
while a write is under way waits for it, and the write's result is applied
before the next one is planned (the written text is the next baseline). The exit and dismissing
the offer write synchronously as before and first wait for a write still under way, so the exit's
write is the last one. After the rename that puts the new tabs file in place, the file is flushed
once more. This asks Windows to commit the rename as well as the contents; it cannot guarantee
what a drive with a write cache will retain if power fails. A handover saved on arrival uses the
same flush.

Each write uses the same rules as the exit, with these differences. A second window writes
neither `terminal-tabs.json` nor `window.ini`, even at close, unless it claims the channel first.
An error claiming the channel grants no write rights. Its tabs go to a file of its own, below.
Never writes `[]`. While the offer is not yet answered, and while
a restore is under way, the file holds the tabs open now and, beside them, the offered or still
to come ones, each session once, so neither the offer nor a tab opened meanwhile is lost. The
write replaces the file only if it still holds what this window last read or wrote. When another
window replaced it, this window saves to its private file and an info bar says so,
coming back whenever the bar is free, until **Save this window's tabs** makes the file as it now
is the baseline and saves this window's tabs over it. Any other failed write is reported once,
tried again after 10 s, then after a wait that doubles up to 5 minutes, and reported again only
after a write has succeeded in between. A close that stopped at a failed save (the window stays
open) does not end these saves; only the close itself is let through at the second try, as its
message says.

Saved tabs that cannot be read at the start (another program holds the file, or it is damaged) are
never written over. Invalid JSON or a file that is not an array is not an empty set of tabs.
The read is tried three times at the start, then again at every slow check;
meanwhile the same info bar says that tabs are not being saved, with **Try again**. Once the file
can be read, what it holds is offered (or reopened) as at the start and the window saves its tabs
from then on. Until then the window keeps its tabs in a file of its own (next paragraph), which
it leaves in place when it is closed, so the next start offers them.

A window that does not write `terminal-tabs.json` (a second window, or a first one that is blocked
or could not read the file) writes its tabs, by the same checks, to a file of its own beside it:
`terminal-tabs-window-<process id>-<time>.json`, with a lock held on `<that name>.lock` for as
long as the window lives (`resume_tabs_side.rs`). Closing a second window keeps only tabs with
unsent work in that file. When there are none, it removes the file and lock. After a crash, a frozen PC or a Windows
shutdown the file stays and Windows has released its lock. The next first window, at its start,
takes the rows of every such file whose lock is free into what it offers to reopen, beside the
first window's and each session once, and removes the file only once `terminal-tabs.json` holds
those rows (or the offer was dismissed). The replacement lists the side files it absorbed: a
crash after the rename but before cleanup does not reopen an already dismissed tab. A damaged
side file is left for repair. A file whose lock is held belongs to a running window and
is left alone. This is done whether or not `terminal-tabs.json` could be read: while it cannot,
only these files' rows are offered, and the file's own rows join them once it can be read, each
tab once (a file this window took in holds its lock, so a second look does not take it again).
With Never, such files are only removed. Only names of that exact form in Switch's
own folder are ever read or removed. A lock file found free and without its tabs file is removed,
and so are the picture and overflow parts (`<that name>.picture-<hash>`, `.large-0`, `.large-1`) of a
window that died after writing them and before its first tabs file: only while the starting window
holds that window's lock (made if it is missing) and the tabs file is still missing. The lock, not
the process id in the name, proves the window is gone, so a reused process id does not keep them;
the lock is held while its name is removed, and a window that takes a lock looks its name up again
afterwards and starts over when it is gone (`core::util::hold_lock`), so no window ends up
holding a lock the others cannot find: it checks the identity of the file, not just its name.

A second window whose first window ended (a crash, or a normal close) tries every 10 s to claim
the handover channel. Once it has it, it is the first window: it serves handovers, saves its tabs
and `window.ini`, and keeps the saved tabs of the window that ended beside its own, also in the
save of its own exit. One of those sessions opened in this window is this window's tab from then
on (closing it takes it out of the file), and dismissing the offer or choosing Never drops them.
A window holding the channel is never a second window: when the saved tabs cannot be read at the
claim (tried three times), it is the first window that could not read them at its start. It writes
nothing over the file, keeps its tabs in its own file, shows the bar with **Try again**, and reads
the file at every slow check; once it can, the first window's rows are kept beside its own. The
exit does the same claim, so a second window closed after the first has gone saves (or, when the
file cannot be read, leaves its own file for the next start) by the one path (`exit_saves`).

**Keeping the offer small** (`resume_tabs_offer.rs`). Because an unanswered offer is saved again
beside the tabs opened meanwhile, each run would add its tabs to the offer, and one Reopen would
some day start dozens of programs. Four rules bound it. A row is one tab: the same session,
or a new conversation with the same draft in the same folder is
not kept a second time beside an open tab or an earlier row (two tabs that are open are always
two rows). A row whose session no longer exists leaves the offer after a scan, unless the scan
found no session at all (it may have failed) or the row holds a draft. Each row carries a count,
`offered`, of the runs in which it was offered and left unanswered while other tabs were opened;
it is written one higher in such a run, an open tab is written without it, and a row that reached
3 leaves the ordinary offer. If it has no draft, it leaves the file at the next save. A run in which nothing was opened
does not count: nothing grows then, and a start that crashed at once must not use the tabs up. At
most 20 rows are offered; only rows ignored before are left out for that, the oldest first, so
every tab that was open when a window last ended is always offered, however many there were.

The cap applies after combining all the windows. An expired draft leaves the ordinary offer,
but its text stays in the file. A separate **Recover** offer lets the user open or dismiss up to
20 such tabs at a time. Always waits for a readable main file before starting its batch. Before
launching anything it writes that batch as manual recovery: if the launch crashes Switch, the
next start waits for the user. A failed automatic reopen with a draft waits for that choice too.

`window.ini` also keeps the Sessions list's folded folders (one `collapsed=` line each, by folder
key) and the Chat drawer's height, saved by the same checks when they change; folders folded in
one run start folded in the next.

Every write of an app file goes through a temporary file beside it (`<name>.<process id>.<n>.tmp`)
and a rename; a crash between the two leaves the temporary file. At startup, on a thread of its
own, Switch removes such files from its own folder and the folders directly in it, only names of
that exact form and only files not changed for ten minutes, so a write another window has under
way is never touched (`core::util::sweep_app_temp`).

Restoration uses the normal resume warning, process scan
and launch reservation, always targets embedded tabs, ignores a stale saved folder in favor of
the indexed one, and reports skipped entries together.

The Sessions tab is fixed. Terminal tabs reorder when dragged past a neighbor’s midpoint.
Right-click actions target the tab under the pointer, not the selected session row. The
account-copy path uses the same fork and cache warning as the Sessions list, and compaction
opens the handover dialog. Renaming a tab that runs a Claude session the list knows renames
the session: its Switch mark (so the list, search, the tab label and a restored tab use it;
`terminal-tabs.json` still holds identifiers only) and, when the tab's live identity is verified,
Claude Code's own name through `/rename <name>`. The slash gate runs this for every tab in either
layout, independently of any old Chat notice. It waits for a verified, quiet, empty input with no
running turn, pending tool, menu or full-screen view, and gives recent typing in the focused
terminal (including the Chat drawer) priority. The tab marks a waiting name and its tooltip
says what it is waiting for. An in-place handover's rename also waits for the new session's first
turn to close: its newest transcript record is `end_turn`, Claude Code's interrupt notice (Esc,
with nothing typed alongside), or an API error notice (a usage limit, an overloaded server;
handovers often happen near limits). A compaction closes nothing. The first prompt can be
recorded while the screen still looks idle, before the new turn draws its working line. Where no
record closes the turn, the wait also ends once the new session has a record and its input has
stayed idle and quiet, with no running call or busy title, for 30 seconds without a break; any
break starts that stretch again. The `/clear` record Claude Code can write at the head of the new
session is not that prompt: with only it recorded, the handover's turn has yet to start, and a
name typed then could stay on the input (it neither starts nor counts toward that stretch). Either
way the ordinary idle checks follow. A handover
that starts a new process uses Claude Code's `--name` instead and needs no idle prompt.

For the in-place handover, Switch notes the verified transcript's length just before its own
Enter on the exact rename line. The next input to that terminal (including a Chat send) bounds
which command record can belong to it. Chat looks for the exact command and its successful
local stdout `Session renamed to: <name>` in that session. Once the input clears, the tab
can still show **Waiting for Claude Code's rename reply** while the transcript catches up.
A refusal stays visible. Missing or ambiguous evidence leaves the divider without a name.
These misses are safe and leave the command row visible: other input (a wheel, a goal reminder in
the same pass) before the command record lands; a first Enter judged withdrawn and retried; a
restart of Switch before the reply; the command and its reply split across history pages after a
restart. A tab rename during the 30-second wait does not end it; only the handover's own request
does. A rename restored from `terminal-tabs.json` after a crash between `/clear` and the first
message has no completed handover to keep the confirmation in: a confirmed reply then finishes
with no status rather than "did not confirm".
Chat skips only the identified command bubble and output card in the root conversation. Session
details still show them, and search and exports read the original transcript as before. Message
times, rewind, and goal tracking continue to use the original item IDs.

In a JSON tab, Switch sends the handover's `rename_session` request once the first handover
message has gone through. Claude Code confirms the requested name with a successful control
reply carrying that request's ID before its deadline in the destination session.
Switch saves the requested name and request ID in `completedHandover.rename`. A
`session_title_changed` event updates the tab title independently. The request produces no
command row to hide.

Switch confirms a staged rename against the same verified session and newer output showing its
exact line in the live input, not against the empty-input gate or a transcript prompt offset.
A line too long for one row is read as Claude Code wraps it itself (not the terminal, whose wrap
marks say nothing there): the mark and a space on the first row, a two-space indent on the
others, and exactly one space dropped where each row breaks, each break where Claude Code
would break (the next row's first word would not have fitted after it, so a draft of several
lines does not read as a wrapped one). Where a row ends is only known within a few columns: the
0.1.8 recording at 100 columns drew a row 95 wide and broke one that would have taken 101, so
readers take a row as surely holding the terminal's width less five (text: less seven), and a
break as genuine once the next word would pass that. A full last row may leave the cursor on an
empty indented row; that is still the line. A name is never typed when it cannot be read back
cell by cell: a mark that combines with the character before it (decomposed accents), a
zero-width space or joiner, a variation selector (emoji forms), a skin tone, a flag's halves,
tags, or a script whose letters take such marks as a rule (Hebrew and Arabic points, the Indic
and Southeast Asian scripts); nor a character Claude Code composes to another one (the Ångström
sign, compatibility ideographs) or one of the nine symbols behind which it draws a blank of its
own (`☝`, `✌`; `screen::gets_a_blank`). Nor is a line that cannot be read back across rows, unless it
surely fits one row: one with repeated spaces or a space other than a plain one (no-break,
ideographic), or with a part without spaces wider than a row, which Claude Code splits mid-run
with nothing dropped. The tab then says to type `/rename` in the terminal instead. Any other
input of several rows does not read back as the line, except its first rows exactly as last read
there.
A message is compared less strictly than a name (`as_drawn`): Claude Code composes accents and draws
only the first part of a joined emoji or a flag with anything after it, though it sends the whole
(2.1.355), so what only joins a character is left out on both sides. Whether a long paste became a
marker is judged by the text as pasted. After a Stop, a message that another, different one sent in
the same turn looks like is not taken back: the input cannot say which it is. It also draws Arabic from right
to left and drops a letter behind a joiner in Hindi: such a message still waits for Press Enter.
It checks for an eligible echo before expiring the wait, so a late tick can still enter it.
A working line, blocking interaction, or pending tool still vetoes Enter. Switch follows the
line until the input is empty at rest. Changing layouts, scrolling or cancelling a draft
preserves only that rename's own stage. Drawer focus still holds other sends and card actions.
If the rename was not entered, Switch waits for the same verified session's live input to show
its exact line at rest, with no turn, menu or other interaction on screen, and takes it off
with Ctrl+U. Whether Claude Code's Ctrl+U clears a wrapped input whole or only the cursor's row
was not recorded (the recorder needs a signed-in profile), so both are handled: what is left, the
line's first rows exactly as last read, is still Switch's and gets another press. Take-back has a
press limit (three, plus one per row of a wrapped line beyond its first), requires fresh output
before repeating a key, and counts time only while the input can be read at rest and the window
allows keys. If the line clears, Switch tries the rename again (at most three attempts).
If terminal input takes over, the process ends, or the session changes, Switch releases the
stage and never clears anyone else's text. Switch keeps what it last read of the input on every
step, the end of its wait for the echo included (its exact line, its first rows, or neither; an
input it cannot read keeps the reading before), and a key in the terminal ends the stage with
that: before the echo showed, it is neither. If it could not confirm or complete the rename, the
tab dot and tooltip report it until the next turn ends, without changing the composer's notices,
except when Switch's text was the last thing read on the input: that holds every send from Chat,
so the composer says so too. Its exact line: press Enter on it in the terminal or clear it. Only
its first rows: clear them, never Enter (that would set a cut name). Other text: the tab only
says the name could not be confirmed. The composer's notice goes once the input at rest no
longer shows Switch's text (empty or other text), or the process ends.
Dedicated polling for that notice stops after 30 seconds; ordinary transcript updates still clear it.
Other commands typed by Chat still follow their
ordinary bounded recovery: panels commands open (for example `/config`) may hide the input for
a minute, after which a line still found there is reported. A blank name clears the mark and
sends nothing (a bare `/rename` would make Claude Code generate a name).
Claude Code's docs say a session answers to the name set with `/rename` or `--name` in
cross-session messaging; its per-process record (`~/.claude/sessions/<pid>.json`, `name`,
`nameSource: "user"`) is not documented. The transcript is never edited. A plain terminal tab,
or a session not yet indexed, keeps a label-only rename until close. Close others keeps the clicked tab
and asks once if any of the others still run. Ctrl+Tab and Ctrl+Shift+Tab keep cycling as
before; Ctrl+1–9 selects a tab only in Sessions or after opening the command palette with
Ctrl+Shift+K, because the terminal encoder can turn Ctrl+digits into meaningful input bytes.
The process-free demo includes a synthetic restore offer; `--demo-offscreen` also exercises
recovery of a maximized window from a disconnected monitor.

## Folder launch defaults and local archive

`marks.json` stores `folders[folder_key].openDefault` (account slug and app) and
`sessions[id].archivedMs` (timestamp). An explicit change or a successful launch through the
Sessions list updates the folder default; cancelled and refused launches do not. The default
Open action uses the session’s last app when there is no folder preference; New session uses
CLI in that case. A removed account falls back to the selected account without changing the
preferred app. Defaults do not change the global account selection.

**A session opens as the account that owns it (owner, 2026-12-11).** Claude Code records the
account a session runs as (`session-owner` records, `accountUuid`) and asks "This session belongs
to another account" when it is resumed as another. So the plain Open (double-click, Enter, the
details pane's primary button, the palette) and **Open a copy** (`launch::fork`, `--fork-session`)
take the account named by the transcript's last `session-owner` record when it is one of Switch's
accounts, matched by each account's `.claude.json` `oauthAccount.accountUuid` (so only an account
logged in to the CLI matches). The app is still the folder default's. With no owner record, both
Open and Open a copy take the folder default. When a session has an owner record that matches no
current account in Switch, plain Open asks instead of falling straight into Claude Code's bare
"another account" prompt: it looks up the owner's email from `account-logins.json` (populated on
background scans from live `oauthAccount` blocks and, when an unknown owner is seen, from each
account's `<cli_dir>/backups/.claude.json.backup.*` and Switch's `settings-backups/*-claude.json`,
never on the window thread), says `"Started as <email>, which no account in Switch is signed in to."`,
and offers signing the remembered (or fallback) account back in, copying to the fallback account,
or **Open as…**. **Open a copy** still falls back to the folder default.

When the user picked the account by name (**Open as…**), that is the yes to a copy: it starts at
once, and a note under the title bar offers Undo for 15 seconds (`copy_undo.rs`). Until the note
goes the original is neither marked nor moved. Undo closes the copy's tab and moves the copy to the
Recycle Bin only if the original holds its messages in the same order and covers its saved files.
Switch compares the contents as well as the IDs before the tab closes and under the delete lock. The saved tab keeps the pick, so it restores as a copy too,
as long as the account's login and the session's owner stay the same.
In every other case where the login differs from the indexed owner, Switch asks before sharing the
conversation.
Claude Code 2.1.346 can wait until the first message to ask which account to use. Its own
instructions for continuing on the current sign-in give Switch a prompt-free path in both
terminal and JSON mode, `--resume <original> --fork-session --session-id <copy>`. The Desktop
link takes only a session id, so Switch offers the copy in CLI. A live terminal notice can also
bring up the card when the indexed owner and approved login confirm the mismatch.
Other saved tabs with a different owner ask the same question even if an older version approved the
resume. A pending fork travels with the tab's saved approval. Closing the tab cancels adoption.
`account_copy.rs` checks the live tab before verification and again before adoption. For an
external terminal, the same process must be the only live match for the allocated session id,
account and folder on both checks. Recycling requires the requested id, both owners, an
unchanged source, matching fork provenance and every user and assistant record retained by the
transcript reader, including parallel tool results and turns bypassed by a late recap. Each must
match by UUID and the duplicate checker's normalized digest, which includes the message type.
The worker gives a partial transcript three seconds to finish, retrying up to four changed versions.
The duplicate checker also requires a byte-identical file at the same relative path for every
file in the original session folder. Switch checks this again under the delete lock. If it recognizes
the copy but cannot verify the history or saved files, Switch transfers the name and pin and
explains why it kept the original. Ordinary forks stay independent.

Only an
automatic switch to the session's owner keeps the folder's default account (storing only the app
when the folder has no saved account, including on Desktop handoff completion); explicit choices
such as **Open as…** still remember the chosen account as the folder's default. The background
session scan (`sessions.rs`) searches backwards in chunks for the newest complete `session-owner`
record. When a transcript grows, it uses cached offsets and fingerprints to validate the owner
anchor and bound the search. Without a validated anchor, a changed transcript is searched back to
the beginning. The activity poll updates the owner when the stamp changes, and Import skips owner
discovery.

### Session launch approvals

An approval names the session the child will run, the account slug and its login UUID, and the
indexed transcript owner seen when the opening was approved. A copy also names its source session
and binds the owner of that transcript. An owner-selected opening requires the login UUID to match
the owner. An explicit opening can approve a different login for that owner. A folder selection is
the launch directory, and a pending folder default records the app and whether to remember the
chosen account. Folder writes take effect after successful spawn. A JSON trust approval applies to
the actual launch directory. It cannot change the approved login, session, or copy source.

| Entry point | What is bound | Where it is checked |
| --- | --- | --- |
| Open | Resumed session, indexed owner, resolved account and login, launch folder, pending default | Resolve ownership on Open. Recheck after the warning, folder picker, or running-record retry and at spawn. Ask before using an unverified fallback. |
| Open as…, Open in CLI, and one-off JSON | Resumed session, indexed owner, requested account and login, launch folder. One-off JSON leaves the default alone. | Recheck when confirming, focusing a waiting tab, and spawning. A changed target or login requires another approval. |
| Desktop handoff | Resumed session, indexed owner, account, approved login and profile stamp, applicable folder default | The worker rechecks the indexed owner and profile stamp after taking the reservation and again after executable verification, just before spawn. A refusal releases the reservation and leaves the default unsaved. |
| Open a copy, including delete after copy | New session and source session, indexed source owner, selected account and login, chosen launch folder and pending default | Confirm the exact source owner and login, including for a fallback. Check the source again at spawn, even after trust or private Claude Code verification. A fork does not reserve the original session. Once either engine starts the copy, the approval refers only to the copy. |
| New CLI session | New session, account and login, launch folder and applicable default | Bind before launch preparation. If settings sync changes the profile stamp, wait for a worker refresh and recheck the same login. The first transcript owner becomes the owner for subsequent resumes if it matches the starting login, including while the tab is asleep or waiting for folder trust during an engine switch. |
| Startup restore | Saved session and copy source if present, account, owner, login, withdrawn approval, chosen folder and pending default | A withdrawn or stale approval requires confirmation. A paused batch carries the same approval until spawn. A saved fresh draft binds its login before preparation and keeps it through private Claude Code verification and profile refresh. |
| Wake and engine switch | The tab's bound launch identity and folder work. A new tab retains its original launch. | Recheck before either engine spawns. An existing session needs a resume reservation at spawn. An unstarted new session keeps its launch arguments and composer. |
| Retry, including running-record settling | The waiting opening's approval, folder and pending default | Retry with the same approval, repeating account selection and asking again if its result changed. No reservation is held while waiting. |
| Folder trust | The waiting tab and its launch folder, with its existing identity and default | Trust sends the tab through the same spawn check. It does not renew an approval. |
| Private Claude Code verification and profile refresh | The original waiting action, including its account, owner, login, folder and default once approved | Completion only makes the action eligible to retry. Recheck the current profile stamp and identity before spawn, using the currently shown tab for delayed JSON starts. |

For approval and trust checks, the window thread checks profile metadata. A worker reads
`.claude.json` and caches the CLI login status and trusted project paths together with the profile
stamp, without reading credentials. A malformed or truncated profile leaves the login unknown.
On a stale or missing result, the opening waits for the worker. A stamp change invalidates both
login and trust information. The final spawn check compares the current stamp with the worker's
result. The demo reads no profile data.

**Open in JSON mode, once (owner, 2026-12-03).** Shift+double-click on a session row opens it in
JSON mode ([JSON-MODE.md](JSON-MODE.md)) as the folder's default account, in a Chat tab, whatever
Settings › Claude tabs › Chat ("Chat talks to Claude Code") and the layout new tabs open in say.
**Open in CLI** and **Open as…** of the row menu switch in place while Shift is held (no separate entry): they read
**Open in JSON mode** and **Open in JSON mode as…** (the accounts, no app choice: JSON mode is the CLI), follow
Shift live while the menu is open, and **Open in Desktop** goes quiet. A plain double-click and Enter open as before; there is no key for
it. The checks are those of Open in CLI: a session open in a tab of this window shows that tab
unchanged, whatever its engine ("Already open in a tab"); one running elsewhere is refused; the
cold-cache and desktop-record question is asked first. Not remembered: the folder default is not
changed, the saved tab has no `engine`, and a restart with tabs, a wake or a relaunch opens it in
whatever the setting says. Where JSON mode cannot run (CLI sessions open outside the window, the
marks file cannot be written) it opens through the terminal and the status says why.

**New session** keeps the editable path, recent-folder search and Browse together. Alongside (or
below on a narrow window), choose Claude, Native or Codex. The existing commands open the same
picker with the requested destination selected. Claude shows the folder's remembered account and
lets you override it for the launch. Desktop chooses its own folder. Native offers what a native
tab's own picker does (`NativeChoices`, also behind Review handover's native list and the model a
tab starts with when none is named): gateway models with their backend, each faster version after
its model with what the list says of its speed and usage, and floating Claude aliases only when
the user picked one before **Read models** named its backend, or when nothing else is listed. The
first model is preselected. An old chat whose endpoint is gone is offered the same list, or its own
model where that is still listed. Without an endpoint it takes you to endpoint setup and returns to the
same draft when Settings closes
(the draft is dropped when another window replaces Settings); Codex uses your CLI
setup without a Claude account. A folder changes the account, and the app only when it has a saved
default for the CLI; otherwise the app chosen stays.

**Open in JSON mode** is a one-off Claude CLI option, shown only when Chat normally uses the
terminal. Switching away from CLI hides it without changing the choice; a new opening always
starts with it off. The checks and fallback are the same as above.

**Use a new worktree** applies to this opening only and starts off. The folder job makes the
worktree with `add_worktree`, as for native tabs, before anything starts: a new branch
`worktree-claude-<six characters>` from the folder's checked-out commit, without its uncommitted
work, in the project's worktree folder (normally `.claude/worktrees`). Claude Code then starts in
the chosen folder's own place in it (`folder_in_worktree`), or at its top, with a notice, when the
commit does not have that subfolder. Native tabs still start at the top. It starts as in any other folder, never with its own `--worktree`, so the tab has Chat, JSON mode,
handovers and reopening after a restart, and reopening makes no second worktree. The folder
default is remembered for the project, not the worktree. When Git cannot make one (no repository,
no commit yet), or the start is refused before that, the window stays open with its choices and
the reason, until the folder or a choice about it changes. A worktree made for a start given up
meanwhile is taken back, unforced, while Switch runs. When Switch quits while Git works, the
worktree stays and Housekeeping lists it. If its submodules are missing, a notice gives the command
to fetch them.

In New session, Review handover and New terminal, what is chosen or ticked has a quiet fill with an
accent outline and accent text (`Draw::mark_chosen`); solid accent is for the main button only.

Archive is independent of Hide and of the Desktop app’s archive flag (`isArchived`). The UI keeps
the two apart by name: "Archived" alone always means Switch's archive (the **Archived here** chip,
the row's Archived mark); the desktop app's flag is **Show sessions archived in the desktop app**
in Settings → Sessions (off by default; such rows are dimmed when shown) and **Desktop archive: yes**
in the details. An age threshold counts
back whole weeks from now, excluding the boundary itself and unknown ages. The preview shows
the eligible IDs and their indexed transcript bytes. Commit considers only those IDs, rechecks
pins, live sessions, embedded tabs, recent launch reservations and transcript modification
times, then saves the marks as one update. An incomplete running scan refuses the operation.
Archived rows are omitted from ordinary views but found in searches; the Archived here chip
appears only while there are archived sessions in the index. Unarchiving preserves Hide marks.
No archive operation relocates, deletes, or edits a transcript (deleting is separate: see
[Deleting a session](#deleting-a-session)).
The session menu explains why a pinned or running row cannot be archived. Folder archive
remains available because its preview can include other eligible rows.

The Markdown report covers all currently indexed archived sessions. It uses bounded
transcript heads/tails for the first dated conversation record and first/last prompt excerpts,
the latest local handover filename if present, and the local stats reader for turns and
context/output tokens (`~` denotes an estimate). Unknown dates or statistics are shown as
`—`. Rendering is pure; Save As warns about conversation text, writes a new file without
replacing an existing destination, and offers to open it explicitly. No AI or network is used.

## Deleting a session

**Delete session…** in a session row's menu (right after Archive session…) moves the session to
the Recycle Bin (or platform Trash on Linux and macOS). It moves the one real
transcript `<config dir>/projects/<encoded folder>/<session id>.jsonl` and, when present, the
`<session id>/` folder beside it (subagents, tool results), which belong only to that session.
The path is followed to the real file first, so a transcript reached from several accounts
through the shared `projects` junction is moved once. The transcript must be a plain file named
after the session whose canonical path lies directly inside a configured account's `projects/`
root; a session folder that is itself a link (or Windows junction) is left in place (and said so),
never followed. Ambiguous session IDs (present at more than one physical path across accounts)
are refused both at confirmation time and again under the delete lock. Manual Delete carries the
confirmed canonical path and file handle stamp into the worker and rechecks them under the delete
lock; if the transcript changed in between, nothing is moved and Switch asks again. Before moving
anything, Switch checks whether the Recycle Bin can accept every item (including Windows' 200
UTF-16 unit path limit, drives with no Recycle Bin, and Recycle Bin capacity limits). When the bin
could take the session but has no room left beside what is in it, or that cannot be told, the session
stays with a notice, whoever asked: emptying the bin helps, so nobody is asked about a permanent delete:

- **Unattended deletions** (automatic handed-over cleanup, copy-then-delete, and handover
  after-deletes) only recycle. If any item cannot go to the Recycle Bin, the whole deletion plan
  is refused before anything moves, the item stays, and Switch shows a notice saying why. They
  never delete permanently.
- **Manual Delete** asks explicitly before deleting anything permanently: if the Recycle Bin
  cannot accept an item, Switch keeps everything in place and opens a second confirmation
  (**Delete permanently?**, Cancel default) naming the session and stating that it will not go to
  the Recycle Bin and cannot be undone. Only after that yes does Switch remove the transcript and
  its folder permanently.
- Every completion notice states what actually happened (moved to the Recycle Bin, deleted
  permanently, or kept with the reason).

The transcript goes first: if it does not move, nothing does. A folder that then does not move is
reported as a partial deletion with its path and reason, never silently. The desktop app's records
(`claude-code-sessions/…/local_*.json`) are not touched; when the session has one, the
confirmation says the desktop app may still list it. Switch checks that each path is gone
afterwards. A native session's history file goes the same way with what belongs to it (its undo
data, subagent records and the like, `core::delete`), from Switch's own `native` folder; **Open a
copy, then delete the original** is not offered for it.

Afterwards the session's own entry in `marks.json` (name, topic, pin, hide, archive, seen time,
handover links) is removed under the marks lock through the marks' merge, so another window's
changes elsewhere are kept; if any session in the current `marks.json` names the deleted session as
its `parentSessionId`, its bare `parentSessionId` link is kept (with all other marks dropped) so
multi-hop handover lineage (`A → B → C`) stays intact for saved worker-call lookups, and if the
marks lock is busy the entry is left untouched. Other sessions' entries, including links that name
it, are kept. Its summary in `meaning.json` is removed. (A summarizing run already going when the
session is deleted can write its summary back; it names a session no longer listed and is never
shown.)

It is refused, with the item disabled and the reason as its hint (Running, Open in a tab,
Pinned), while the session runs (a live pid in any account's `sessions/`, including the
desktop app's), while a tab of this window shows it, or while it is pinned. The confirmation
names the title, folder and "moved to the Recycle Bin"; **Delete** is not the default button
(Enter and Escape cancel). Pressing it checks the window's own state on the window thread, releases any open details reader
for that session (so Windows does not hold handles inside its folder), and runs the saved-pin
check, launch reservation lock, running check and Recycle Bin move on a worker thread (at most four
in flight; the row is marked Deleting and cannot be deleted twice). The session stays in the list
until the worker reports success (`take_delete_jobs`), at which point its marks, summary and list
row are removed; a refusal or shell failure leaves the session in the list and shows the error
notice. `--demo` deletes nothing and says so. The Delete key still toggles **Session hidden**.

**Delete the original afterwards.** The row menu's **Open a copy, then delete the original…**
(after Open a copy) opens a copy as the current account after one confirmation (which carries the
cold-cache warning when it applies), capturing the original's canonical path, handle stamp, and
last conversation message UUID before copying. It deletes the original only while the copy's tab
is still alive and once the copy's transcript contains both the copy's session ID and the
original's last conversation message UUID. Under the delete lock, Switch proves the copy as it does an
account copy (the whole history and the files of the session's folder), and rechecks the original's
identity, account-root containment, ambiguity, and Recycle Bin acceptance before moving marks/pins
or recycling. Until then the original is kept; if the copy's tab ends first, it is kept and a
notice says why (a copy in an external terminal is waited for while the window runs). The check
runs with the running poll. Plain **Open a copy** is unchanged and deletes nothing. The handover
dialog's review step has a checkbox **Delete the original session afterwards** (Alt+D), off each
time the dialog opens. It acts only after the handover fully succeeded: the expected Claude
transcript appears in the session list, or, continuing in place, the
first message taken and the tab following the new session; there it also refuses unless the tab
follows a session other than the original. Every queued handover/copy delete carries its approved
canonical path and coverage stamp into the worker and rechecks coverage under the delete lock
right before recycling. When a check fails then, the original is kept with a notice naming the
reason (a handover opened in a new tab from the session's own tab therefore keeps it until that
tab is closed and it is deleted by hand). Automatic handover keeps the original at handover time
so the new session can read the old transcript for details.

**Removing a handed-over session once its successor is done.** With **Settings → Handovers → Remove
a handed-over session once its successor is done** (`compact.cleanupHandedOver`, on by default),
Switch's periodic scan and running poll run a background cleanup off the window thread
(`claude_switch_core::handed_over`, `bins/claude-switch/src/handed_over_cleanup.rs`). Cleanup does
not run while `config.json` is damaged (and rechecks the saved setting under the delete lock),
while saved tabs are unread, or before a complete scan has finished (persisted across activity
polls). A handover with a native session on either side never deletes the original: Switch offers to
archive it once the new session has answered (`handover_archive_ready`). It protects running tabs, sleeping tabs, deferred JSON/stream tabs (`waiting_to_resume`
and their resume IDs), and pending restore requests. For each session marked `handedOverTo`, once
its successor has a started transcript (no pending launch pin, and at least one dated conversation
turn) and either:

- the successor is no longer running or open in any tab (including sleeping/deferred tabs and
  pending restores), or
- the successor has itself handed over to a started session (allowing older sessions in a handover
  chain `A → B → C` to go while the newest predecessor stays for the active tip),

Switch verifies the persisted handover coverage boundary (`handedOverCoverage`: canonical source
path, covered byte length, and SHA-256 digest of the covered prefix, plus only bookkeeping or an
allowed skill tail past it, in which every call announced by `call-started` or `file-history-delta`
has its result; originals whose coverage cannot be shown are kept). Eligible sessions
are moved to the Recycle Bin (or platform trash on Linux/macOS) through `delete::delete_unattended`,
rechecking saved config, marks, coverage, file stamp, ambiguity across accounts, and canonical
containment in a configured account's `projects/` root under the delete lock. Its marks are
cleaned through `Marks::forget_recycled` (preserving bare `parentSessionId` links for lineage) and
its kept summary is removed from `meaning.json`. A failed or permanent check keeps the file, logs
the reason, shows a notice when an item could not be recycled, and skips that session until its
state changes so it never retries in a tight loop. When one or more sessions are removed in a
pass, Switch shows one short notice (e.g. "Removed 2 handed-over sessions; they are in the Recycle
Bin").

**A pinned original.** A pinned session can be handed over and, with the box ticked, deleted: the
dialog's box is the choice, and the delete keeps the same checks and confirmation path as any other
(the pin is not one of them any more, because it has moved). When a handover of a pinned session
succeeds, that is when the session list sees the new tab's expected transcript or, in place,
the first message is taken, the pin moves to the new session and the old one is unpinned, whether or
not it is deleted. Its other marks and links stay. The early link of an in-place handover (made when the tab follows the new session, before the
first message) moves no pin; rolling it back restores only fields the handover changed, leaving
the user's other marks alone. A new tab that fails to start leaves the pin on the original.

Moving a pin never leaves a saved state with it missing from both sessions or added to both:

- For a new tab, the links reserve the new ID and record the expected transcript path. A scan
  that finds that ID at that path takes the marks lock, checks the link and current pin, and
  writes both pin changes together. This part can finish after a restart. In place, the links
  and pin move together when the gate writes the first message's Enter.
- The pin moves only with the link. A handover that would end in the session it left links
  nothing and moves nothing. A new session the user already pinned keeps that pin, and the old one
  still loses its own.
- Whether the old session is pinned is read from `marks.json` as saved at that moment
  (`Marks::refresh`), not from what this window last saw: a pin set in another window moves too,
  and a pin removed in another window is not given to the new session.
- The delete comes after that save and checks the saved pin again. If the save failed (another
  window was writing), the file still says the old session is pinned and it is kept with a notice;
  the save is tried again.
- When a new tab fails to start, the new session's whole entry is removed (it never existed) and
  the old session keeps its pin and gets back its earlier link, so changes another
  window saved in between stay. If that save fails, it is tried again and the exit saves it.

If only the shell starts and no transcript appears, the original stays pinned. When that tab
ends or is closed with no transcript at the expected path and no session with the new ID in the
list, nothing can write it any more: the new ID's whole entry (its pending pin and links) is
removed and the original gets back its earlier link, as after a failed start, so no "ghost"
pin or "Handed over" mark is left for a session that never existed (2026-12-01). A ticked
delete is then reported as kept. A tab that ends after Claude Code wrote the new transcript
keeps its launch for the scan that lists the session, which moves the pin and
deletes the original as asked. Only the launching window knows the tab, so a reservation
whose window closed or restarted first may still outlive the launch. A request to delete the
original is not replayed after a restart; in the launching window a changed original is also
kept.

When the in-place save of a moved pin fails (another window was writing marks.json), the
original's delete is refused because the file still says it is pinned; the notice says the pin's
move is not saved yet and to delete the original by hand afterwards, not "Unpin it first"
(which the window, showing it unpinned, would contradict).

## Housekeeping

**Housekeeping…** (main menu, command palette, and Settings › Sessions) is a page that groups
what sessions leave behind, with sizes (`claude_switch_core::housekeeping`,
`bins/claude-switch/src/housekeeping.rs`). The scan only reads. What the user ticks and confirms
goes to the Recycle Bin (see "What can be removed" below), and nothing else is ever moved. Scans run off
the window thread while the page says "Looking…". Each scan carries a generation number so
reopening the page drops stale results. **Look again** starts a fresh scan. `--demo` lists made-up
rows.

`claude_switch_core::housekeeping::report` turns a scan and orphaned marks into a grouped report:

- **Top summary**: total size across all groups and the two largest non-zero groups with their
  counts and sizes (for example, `Build folders: 41 GB in 12 folders`).
- **Collapsible groups ordered by total size, largest first**: Build folders, Git worktrees,
  Folders that once were worktrees, Handover notes, and Orphaned session marks. Each header shows
  its disclosure chevron, count, total size, and group-level detail (such as drive free space or
  marks completeness). Empty groups and small groups (under 10 MB) start collapsed unless every
  non-empty group is small, in which case the largest non-empty group starts expanded. Clicking a
  header expands or collapses it, and expanded groups are remembered while the page stays open
  (including across **Look again**).
- **Items sorted by size, largest first** (with safer-to-remove items first on size ties). Each
  row gives one plain line saying what the item is and, only where the scan knows, whether it
  looks safe to remove by hand (for example, a merged and pushed worktree after checking
  `git status`, a missing worktree whose registration can be pruned, or an empty former worktree
  holding only `.git`). Where the scan does not know, it does not guess. Rows have
  **Open folder** (on Windows, for existing folders), **Copy command** or **Copy path**, and
  **Remove…** where the row can go.
- **A filter** above the list: All, Can be removed and Only reported, each with its count.
- **A selection**: rows that can go have a checkbox, and a group's header ticks all of its rows in the
  current filter. Ctrl+A ticks everything the filter shows, or nothing when all of it is ticked. Up and
  Down move, Space ticks, Left and Right fold and unfold, Delete asks about the ticked rows. The
  footer shows how many are ticked and their size next to **Remove N…**. A row without a checkbox says
  in one sentence why it is only reported.

What it lists, in groups:

- **Git worktrees** of the session folders' repositories (found through `grouping::project`,
  including repositories whose sessions are all in linked worktrees). The page runs `git version`
  once per scan with repositories and reports “not checked” if Git is unavailable, older than
  2.45.1, or its version is unrecognizable. On supported versions, `git worktree list --porcelain -z`
  reads linked worktree registrations and their branch, HEAD, and lock state. A commit counts as
  merged when the main checkout's branch holds it, or the remote-tracking branch that branch follows
  (`origin/main`), as last fetched: the local one can be far behind. The scan and the check before a
  move use the same rule (`merge_refs`), and the row names the branch that holds the commit. After a squash or
  rebase merge the tip is in neither, and the row says that Git cannot tell. A detached main checkout
  leaves merge status unknown. `git rev-list --count <oid> --not --remotes --` counts commits absent
  from remote-tracking refs. These commands use a scrubbed Git environment, with lazy fetch, tracing
  and optional locks disabled. The scan never runs `git status` or `git diff`. On Windows it reads
  the files and the index of a worktree that is idle, on a branch, merged and pushed, to say whether it can go.
  Rows show activity, size and whether uncommitted work was checked. Existing checkouts offer a copyable `git -C <path> status`
  command. Missing checkouts offer a `git worktree prune` dry-run command for reviewing registrations.
- **Folders that once were worktrees**: a folder whose `.git` file names a `.git/worktrees/<name>`
  record that is confirmed missing (`NotFound`) and whose main repository's `git worktree list
  --porcelain` succeeds and confirms the folder is unregistered (on any git error, kept). Looked for
  at the session folders (and above them), beside the repository's linked worktrees, and in Claude
  Code's own `<repo>/.claude/worktrees`; beside the worktrees only those that belonged to that
  repository. Git can no longer verify the work one contains, so only a folder with nothing but
  its `.git` file can be removed. The row offers **Open folder** (on Windows) and **Copy path** for manual inspection.
- **Handover notes**: each saved note (`handover/<id>-<stamp>.md`) has a size,
  a copyable path and an unopened-marker status. A marker is shown even when it is a dangling
  link. `compact --open` marks its note too, until the window has delivered it. An absent marker leaves
  delivery unconfirmed (`--save` and older versions mark nothing), and the row says so.
- **Session marks**: a count of saved `marks.json` entries whose session is absent from the
  session list and whose transcript was not found at its recorded path, in configured or
  retained accounts, or in the saved Import sessions source. The section lists each session's
  saved name or ID. It excludes entries without a recorded transcript and entries waiting for
  a handover's new session. If an account or saved import source cannot be read, the page
  reports the incomplete scan. Normal session refreshes prune marks after at least 90 days of
  observed absence (see "Recent sessions and local marks").
- **Build folders**: cargo's output folders, known by the `CACHEDIR.TAG` cargo writes into a target
  folder (never following symlinks or junctions). Found in the **Build folders** named in Settings ›
  Sessions (`buildFolders` in `config.json`; for example `D:\cargo-build; E:\cargo-target`): each
  named folder, each folder directly in it, and each one's `target`. For each session folder,
  the page lists every tagged `target` directory between that folder and its Git checkout root
  or filesystem root, inclusive. If a component of the session path is a link or junction, its
  default build folder is marked “not checked (path goes through a link).” A missing path or
  a path that cannot be verified also gets a “not checked” row with the reason. The page checks
  discovered repository and worktree roots.
  The scan checks the nearest direct `build.target-dir` setting by walking up the config chain
  and then consulting Cargo home. In each directory,
  `config` takes precedence over `config.toml`. Relative config paths are resolved from the
  config directory's parent. `CARGO_TARGET_DIR` overrides `CARGO_BUILD_TARGET_DIR`, and either
  overrides the config. Relative environment paths are resolved from each invocation folder.
  The inventory uses the directories and tags on disk. It never reads Cargo manifests or runs
  Cargo. An `include` key makes the configured build folder “not checked (config uses include)”
  for the folder whose config chain contains that key. Tagged `target` directories are still listed.
  The section's heading gives each drive's
  free space and size. Each verified Cargo-tagged folder offers its exact path
  to copy. To clean manually, run `cargo clean` from the relevant workspace after reviewing the
  folder and its contents. One clipboard worker processes copy requests in click order across
  dialog instances and sends each result to the generation that requested it.

### What can be removed

Until 2026-12-22 every group was list-only, because no kind could be proved safe to remove. The owner
found a long list with nothing to do on it useless, so what the user chooses can now go, with what
spoke against it handled per kind (`core::housekeeping::remove`). `ReportItem::removal` holds either what to
move or the sentence that says why the row is only reported.

- **Build folders** go, on Windows only, when the tag is still there, no session or tab that Switch
  knows of works in a project that may build into them, nothing in them changed in the last 24 hours,
  every entry at the top is one cargo makes, Git tracks nothing in them, they hold no repository (with a
  checkout or bare), no link in them leads out and no drive is mounted in them. A project may build into
  its `target` and into every `target-dir` and `build-dir` that a Cargo configuration around it or Switch's own environment
  names; of a path with a template (`D:/build/{workspace-path-hash}`) the folder before the template
  counts. The folders under such a hash lie two deep; the scan does not look for them, and the page says so.
  A configuration that cannot be read, or that uses `include`, keeps every build folder while
  something works there. What a user put deeper down by hand is not recognized, and the question says so.
- **Git worktrees** on Windows can go to the Recycle Bin when both the repository and the linked
  checkout are idle. A tab inside a sibling checkout is exempt only with a matching Git marker and
  backlink. A missing folder outside the selected checkout does not keep it busy. Uncertain paths
  still block the move. An empty regular `MERGE_RR` left by Git is harmless. Any contents or a link
  keep the checkout. The worker checks cancellation between file chunks and while waiting for Git.
  The worker checks a full day of rest throughout the tree, reads tracked bytes
  against Git blobs, and names every ignored file in the question. It keeps links, nested repositories,
  oversized lists, unknown layouts and files that require checkout transformations (with
  `core.autocrlf=true` all text files). Remote-tracking branches are the local evidence of a push. No fetch runs.
  A commit that only the worktree's own reflog or `ORIG_HEAD` names keeps it, unless the reflog of a
  branch that still exists (`logs/refs/heads` in the common Git directory) names the same commit, as
  after an amend or a rebase: that log stays. The log of a deleted branch, or one that cannot be read, does
  not count. An empty worktree reflog, as Git leaves it when all entries expired, names nothing; a
  missing or damaged one keeps the worktree, and so do more than 1024 commits. A date in the future
  keeps it too. Each reason names the file, folder or commit it is about.
  The preview binds the folder identity, branch, HEAD, registration and ignored paths. The move repeats
  those checks with a held directory, including inside the bin callback. The question says which commit
  and branch the folder equals and which branch holds it, which ignored files are in no commit, and that the
  branch stays. Git keeps the registration until `git worktree prune`; restoring the folder before that makes the
  worktree work again. Git's own cleanup prunes one unused for three months.
  The shell move by path is not an atomic Git operation.
- **Folders that once were worktrees** go when Git still does not list them and they hold nothing but the
  `.git` file, which still names the same repository.
- **Handover notes** go when they have no unopened marker, are older than 24 hours, and neither
  their session nor one it was handed over to is open. An unmarked note may be one on its way to
  its session, hence the day.
- **Orphaned session marks** are only reported. They are entries in `marks.json`, take no space, and Switch
  prunes them after 90 days of observed absence.

One question names the number, the size and every path of what goes, per kind; a folder inside another chosen
one goes with it and is counted once. A worker then takes one item at a time. It opens the item and keeps it
open and checks its identity before and after the final inspection. Once the Recycle Bin has finished
its checks, the worker checks the item again. It walks the build folder again and asks Git whether any file
is now tracked. It verifies the former worktree marker is still a single line and checks that Git still
leaves the folder out. For a handover it checks the note’s age, its unopened marker and open sessions again
under the retention lock. Cancelling during the check keeps the item. What stays says why on its row. Closing the page does not stop
the moves, and a page opened meanwhile shows them and looks again at the end.

What is in use comes from this window's tabs (sleeping ones and native chats included), Claude Code's records
of running sessions, and writer locks. A native session in another window is found by the lock beside its
transcript. The headless program keeps its sessions in its own folder, where Housekeeping reads the
locks too; with `--session-dir` it holds a lock beside a small note there (`elsewhere/`) while it
runs. A lock that cannot be tried, a record without a folder or a session whose folder nothing tells stops the
move: not knowing means keep. A headless program older than this, a shell and a build started by hand are not
known; the rest period and, on Windows, open files are what protects their folders. A sleeping tab of another
window is not known either.

On Windows files and folders go through `IFileOperation` with `FOFX_RECYCLEONDELETE`, without connected
files (`report.html` and `report_files`), and with a progress sink that ends anything but one move of the
whole item to the Recycle Bin, so it cannot turn into a permanent delete and asks nothing. The shell
refuses a folder in which a program has a file open. Afterwards the item kept open must be found in the
Recycle Bin. The bin takes no path past 200 UTF-16 units and nothing larger than its own limit;
such a folder stays and its row says so. Past its limit Windows deletes the oldest things in the bin for
good, so an item also stays when it and what lies in that drive's bin already would pass the limit
(`delete::check_room`), or when one of the sizes or the limit cannot be read, a policy sets the limit, or
the drive is mounted in a folder. Each item is weighed right before its own move, one move at a time in this
process, so what a batch moved first counts. What another program puts in the bin in that moment is not
seen. The deletion of sessions and hidden duplicates asks the same. On Linux the move uses `renameat2(RENAME_NOREPLACE)` into the home
Trash. A competing file keeps its name and Switch tries another. A move across drives or on a filesystem
without this guarantee is refused. macOS uses the system's Trash.

Each Git command has 30 seconds and is then ended with everything it started, and the item stays. When the
window is asked to close, the checks stop, what did not move yet stays, and the window waits only for the
move under way, at most 35 seconds in case the shell hangs.

What is left: the shell takes a path and not a handle, so something that starts in the moment between the last
look and the move is not seen. The item can then be restored from the Recycle Bin.

## Clean up duplicates

Copies of a session still collect: Open a copy, forks and `--fork-session`, and account copies
from before `account_copy.rs`. **Clean up duplicates…** (the session list's archive menu and the
palette, command id 251) lists them first and deletes only what the user ticks. Anything
unverifiable is kept.

The scan (`claude_switch_core::duplicates`) reads each listed session's transcript up to 512 MiB
(anything larger, unreadable, or modified while being read is skipped and kept; only one within 64 MiB
can be hidden, a longer one is read to see what it holds), so it runs
off the window's thread in a `Job` while the dialog says "Scanning the transcripts…". Each scan is
tagged with a generation number, so closing or reopening the dialog drops any older scan's result.
Every non-blank line must parse as a JSON object; only an explicit allow-list of non-displayed
bookkeeping records (`core::records`: `progress`, `summary`, `ai-title`, `cost-state`,
`file-history-snapshot`, `turn_duration`, non-enqueue `queue-operation`s and the like) may be ignored.
The announcement of a call (`call-started`, `file-history-delta`) is ignored when the transcript holds
the call's own message with the same input, which is compared; without it the session is kept. Every
conversation-carrying or user-visible record (`user`, `assistant`, `attachment`, `away_summary`,
`local_command`, `stop_hook_summary`, `informational`, `compact_boundary`, `microcompact_boundary`,
`task_notification`, `api_error`, `permission_retry`, `custom-title`, `last-prompt`, `agent-setting`, and
`queue-operation` enqueues) is compared as a whole JSON record. The comparison ignores the
copy's `sessionId` and `timestamp`, compares recorded `cwd` paths without filesystem access
or case folding. On Windows the verbatim prefix and terminal dots or spaces in a
component remain significant. It translates parent, tool-result
and rewind links through the matched record UUIDs. Unknown types, duplicate UUIDs, and links
whose targets cannot be proven keep the candidate. A link to a record neither transcript holds (what came
before a compaction) is the same when its id is.

Three things differ between a session and its own fork without either holding a word of its own, so
they are not compared (2026-12-22; before that no real fork could match): the context Claude Code writes for
itself (`records::own_context`), the session's name (`custom-title`), and the record of a queued or last prompt
whose own message the same transcript holds. Each queued prompt needs a later prompt of its own with the same
text, so one that was never sent is compared, also when the same words were sent before. A last prompt must be that of the
prompt right before or after it. Links
to these records are followed to the nearest compared one. Seven more top-level fields that only say which run
wrote a record are not compared either (`PER_COPY_FIELDS`: `requestSessionId`, `promptId`, `slug`, `forkedFrom`,
`turnAttributionKey`, `entrypoint`, `sessionKind`): in the owner's sessions they are what differs between the same
message, under the same UUID, in a session and its fork. The same names inside a message count, and so does every
other field. Undo of an account copy and the check that a copy is whole, before its original is deleted, use the same
list but compare UUIDs and links as they are. The second also uses the same rule for queued and last prompts, and
still needs the session's names (at any place: a copy has the name once, not after every turn) and the context records
in the copy. Real `--fork-session` copies (2.1.330 to 2.1.357, compared by structure) showed what else differs without
anyone's work: a result of calls made together hangs off the record before it (`sourceToolAssistantUUID` still names its
call), and a file snippet also has its `displayPath`. Both checks allow these. Undo also allows a copied record another
parent or folder, and the reminder Claude Code writes about a `/rename`. A copy in another folder, or
without some record of the original (a notification taken off the queue, a last prompt that repeats no message beside
it, an empty thinking record), is not proved whole: the original stays. Only `/fork` announces its source
(`<fork-source>`). Each transcript's whole-file SHA-256 digest
is recorded during the scan.

Three kinds are listed, each under its own heading:

- **All in** (a copy): session A is in the same project as B, begins with the same record, and its records
  appear in B in the same order (a subsequence, counting repeats). A record on A's active branch must also be on B's: after a rewind the turns
  left behind are still in the file, but no longer in the chat. Of two sessions with the same records
  (a branch nobody went on with) the one with a name of its own stays, else only the one changed later is
  listed; at equal times the ID decides. The holder named is the
  longest such session, which is never listed itself. Two sessions that went on separately from one
  handover note each hold turns the other lacks, so neither is a copy.
- **Almost the same (report-only):** at least half of A's messages (and two or more) are in B, but not
  all of A is. The row says what A has of its own: a number of messages, only other records or another order,
  files in its own folder that B's folder lacks, or a size over 64 MiB. It can never be hidden, because hiding
  it would hide something that is nowhere else. **Show in list** selects it in the session list.
- **Handed over (report-only):** the opening human message of session N (ignoring leading internal
  records such as `isMeta` or `/clear`, while counting image-only, document-only and queued human
  attachment openers so a later pasted note can never take the slot) is a handover note — either a
  `## Source session` section whose `ID:` line names session O, or Switch's file-based opening
  (`Read the handover file at "…"` for a saved handover in `claude-switch/handover` named after O)
  — every conversation turn of O carries a usable timestamp, and O has no turn timestamped after
  that message. Because N holds only a summary, these rows are listed with a "Report only" reason
  and are report-only unless O also passes the full content-coverage check (in
  which case it is listed as **All in**).

A running session, a session open in a live tab (sleeping tabs stay listed but disabled), a
session whose id exists at more than one distinct physical path across accounts (tracked before
deduplicating in the session index and re-checked across all accounts, marking any metadata error
as partial and counting transcript-file links only for ambiguity), a candidate whose sibling
`<id>/` folder holds any file not present byte-identical at
the same relative path in the holder's folder, an oversized transcript, and a transcript changed
in the last 15 minutes are never listed. If any account's `projects` folder or project entry fails
metadata or cannot be read, the scan keeps everything. The footer counts what was left out as running or just
changed, and as unreadable. Rows are keyed by owning account and
transcript path, not by list index; copies come first and no row is ticked by default. Open
dialogs update live when running state or tabs change. A row that is pinned, in a sleeping tab or
report-only is shown with that reason and cannot be ticked. A report-only row has no checkbox, and a click on
a row that cannot be ticked shows the whole reason. Ctrl+A or the heading ticks every copy. A session that is the holder for
another ticked row cannot be hidden in the same batch: pressing **Hide** unticks any
conflicting holder with an inline notice and hides nothing until reviewed again (the worker also
refuses such a holder as defense in depth).

**Hide** runs on Windows on a worker under the launch lock. Linux and macOS list the findings
and leave transcripts visible because Switch cannot exclude concurrent writers there. The worker
rechecks pins, running state, account
identity, the whole-file SHA-256 of both transcripts and the sibling folder's content coverage. The holder
is kept open against writing and replacing until the candidate is hidden. One that grew since the scan is refused, since
a rewind in the new part was not compared.
Switch leaves the session's folder, marks and summaries in place.

Before renaming anything, Switch writes a record to
`<appdata>/claude-switch/hidden-duplicates.json`. Each record stores the canonical project
directory, original and hidden filenames, verified byte count and ring SHA-256, file identity,
holder session ID and hide time. The transcript stays in its own project directory as
`<uuid>.jsonl.switch-duplicate`. Windows renames the same open file that Switch verified
while denying write and delete sharing. Open ancestor directories deny delete sharing
to keep the checked path in place. Switch checks the identity of the file at the hidden path before
hashing it. If that identity still matches but the digest changed, Switch tries a no-overwrite
rollback through the open handle. It preserves the names and record when the identity cannot be
verified or a rollback fails, and reports both paths.

Switch indexes only files ending in `.jsonl`. An isolated Claude Code 2.1.340
`claude --resume` picker check showed the ordinary `.jsonl` control and excluded the
otherwise equivalent control with the hidden suffix. Both appeared when the second control
was renamed back to `.jsonl`. **Hidden duplicates** in the same dialog
reads only Switch's records. Select an entry and choose **Restore** to rename it back.
Restore verifies the recorded file and requires a direct path under a configured projects
root. It requires the identity recorded at Hide and checks the restored file's identity
and digest before clearing the record. The identity is the volume serial and full 128-bit
file ID on Windows, or the device and inode on Unix. Restore leaves the file and record
in place if the saved identity is missing or cannot be verified before the move. A mismatch
after the move keeps the record and reports both paths. An occupied original name keeps
both files. Unreachable paths stay listed for a later scan.

Refresh reads the index without taking a lock. An interrupted operation with the hidden name
absent and a file at the original name stays listed. Switch checks it with a read-only
handle that allows concurrent reads, writes and renames on Windows. A size or
modification-time change during the read leaves the row unverified. Switch calls it the
visible transcript only after verifying both identity and digest. Choose **Forget this record** to remove
that entry without touching the file. Index writes use a dedicated lock. Hide, Restore,
Remove and Forget also share an operation lock, so Forget cannot remove a record while its file
is being moved. Recorded hidden sessions count as present for mark pruning and Housekeeping
(including a record whose removal was interrupted while staged).
When the hidden index cannot be read, Switch skips pruning for that scan and Housekeeping
reports that it could not verify the marks.

**Removing hidden duplicates for good.** In **Hidden duplicates**, no row is ticked by default.
Tick the entries to remove and choose **Remove…**; a confirmation dialog (with Cancel as the
default button) names the chosen entries and explains that they are moved to the Recycle Bin,
never hard-deleted. On Windows, removal runs on a background worker under the operation lock:
Switch opens the project folder using its exact verbatim spelling without traversing symlinks or
junctions, verifies the hidden file's saved identity and SHA-256 through an exclusive handle,
checks that both the hidden path and the staged path can be passed to the shell without stripping a
trailing dot, trailing space, reserved device name or reaching the 200 UTF-16 unit Recycle Bin
limit (`TOO_LONG`, never falling back to a permanent delete), and checks that the drive's Recycle
Bin accepts it. Before moving anything, Switch records a unique per-attempt staging folder name
(`.rm-<nonce>`) in `hidden-duplicates.json`, creates that private staging folder and holds it open
without delete sharing so it cannot be renamed or swapped for a link, moves the verified handle
into it by handle (as `<uuid>.jsonl`), atomically reopens the same handle with read access and
delete sharing (denying write sharing so bytes cannot change), opens and keeps a verifying handle
on the staged path through the shell call, moves it to the Recycle Bin through `IFileOperation`
with `FOFX_RECYCLEONDELETE` and an `IFileOperationProgressSink` that aborts any non-recycling
delete and requires a recycled item, and verifies through the still-open guard handle that the
exact file landed inside the Recycle Bin (same drive `$Recycle.Bin` `$R…` entry with its `$I…`
metadata file, not merely outside the project directory) with unchanged identity and digest before
removing the empty staging folder and clearing the record. Whenever exact identity, Recycle Bin
placement or content cannot be proved — including on Linux and macOS, where POSIX Trash APIs take a
path and cannot exclude concurrent writers — Switch keeps the file and its record. Interrupted
removals are recovered on later scans using only the record's saved provenance (never
suffix-scanning directories, never traversing links or junctions, and verifying identity and digest
before renaming back from the staging folder); entries on an offline drive stay recorded and
retryable on subsequent scans without requiring a restart. Ordinary session-list Delete uses its
existing implementation.

## Background notices and notification area

An embedded Claude tab can ask for attention when it is not the focused window's selected
tab. The watcher reads the same bounded transcript tail and uses the Sessions list's Waiting
classifier, even if the Session view is closed. A distinct real user record re-arms the notice;
terminal bells and a recognized interactive permission prompt share the same per-turn deduplication.
Old completion records do not notify on resume. The mark clears when seen or when a new turn starts.
The permission prompt check recognizes English Claude CLI text; a changed or unrecognized prompt
without a bell is not detected. A very long turn whose user record has fallen outside the bounded
tail cannot reliably be distinguished from the previous turn.

The head says what happened and where ("Finished · project"), where the tab knows it: a JSON tab
from its requests and results, a terminal tab from its permission prompt and the transcript's end
of a turn. A turn whose last record is an API error or a usage limit (`isApiErrorMessage`) has
"Failed", also in a JSON tab whose transcript is read before the process says so. The place is the
user's name for the session, else the project's folder, or the path where that is a drive's root.
The user's name is one given with a rename in Switch, or typed when the session was handed over. It
goes on through later handovers and copies. A name that Switch suggested from a title is not the
user's. A `custom-title` record does not tell the two apart: `/rename` and `--name` write it alike,
and Switch uses both to give Claude Code suggested names. So a name given only with Claude Code's own
`/rename` is not in the head. After a bell alone, or a request that Chat could not read or answer,
the head is the place alone. A plain shell has no place: its bell shows the tab's name.

A native tab uses the same visibility check, settings and heads (`docs/NATIVE-AGENT.md`). The chat
reports outstanding permissions and questions from its own session and confirmed children.
The request kind, session and ID survive a revision or reconnect. Seeing the tab or settling
the last request clears the mark. Saved chat rows keep the asking session, request ID, kind
and seen flag. Confirmed unseen requests regain a mark on restore without a repeat toast,
even when the child list arrives later. Starting work clears the previous turn's mark but
keeps an outstanding unseen request marked. A running
turn becoming idle or broken and deletion of the session also request attention. The turn
number travels with the status so a fast turn can finish between two paints. Opening idle
history is quiet.

The unpackaged Windows build uses `Shell_NotifyIcon` balloons rather than registered Windows
toast activation. There is no installer or Start menu identity requirement. Window subclassing and
popup menus stay on the owning window thread as Windows requires, while every `Shell_NotifyIconW`
call (add, version, tooltip modify, balloon, delete, including on `WM_NCDESTROY` and `Drop`) runs
in FIFO order on a dedicated worker thread (`tray-shell`) so a wedged Explorer cannot freeze the
window; completions wake the window with `Event::Pending`, stale results from before an Explorer
restart are ignored by generation, and `Tray::pending()` stays true until the initial registration
answers. **Toast and mark** requests a balloon when the optional tray icon is present and flashes
the taskbar once; without the icon it only marks and flashes. **Mark only** does not flash or
request a balloon. Windows can suppress balloons. Clicking one opens its associated tab if still
available. Explorer restart re-registers the icon. Close to tray hides the window only if the icon
successfully registered (and minimizes while registration is still pending); its Quit command uses
the usual running-program confirmation.

When usage warnings are on, running embedded Claude sessions can request their accounts'
readings through the existing five-minute automatic throttle and cooldowns, even when hidden.
Successful readings can trigger one 80% and one 95% notice per account and session, week, or
model reset window. With no tray icon, a background warning flashes the taskbar and is shown
in the window when it regains focus. `usage-notices.json` remembers the thresholds across
restarts; it stores only account slugs, limit labels/types, resets and notified thresholds.
Without a reset timestamp the app cannot distinguish subsequent windows for that limit.
The usage pop-up can offer an account with a recent, comparable reading below the warning
threshold. This opens the handover dialog for the visible tab and preselects the account;
it neither closes the running tab nor sends the transcript at the click.

`--demo --demo-notifications` uses two synthetic tabs and usage readings without a CLI launch or
a request. The tray tooltip has a 127 UTF-16 unit Windows limit, so long lists may be truncated.

## The OpenCode CLI

`crates/opencode` is the MIT-licensed `opencode-cli` workspace library. It centralizes native
executable discovery, bounded no-window process capture and deadlines, model IDs, and cancellable
UTF-8 stdin prompts. Switch uses it for handover summaries and search, when the user chose an
OpenCode model for them, and supplies its sanitized child environment and the standalone text-only
agent. It never talks to OpenCode's server.

For longer handovers, the preview names the file-based behavior. Open saves the exact preview
under the app's data folder, including edits, before constructing a first prompt that names the
absolute path and asks Claude to read it in full. It does not send the oversized text in a
command-line argument. `--demo --demo-compact-long` shows a long handover with synthetic data and starts no child programs.

## Chat over the terminal

**Clicks belong to what was shown.** A Chat press and release must name the same tab and
control. Stop also names the turn. A question button names the card and page last drawn;
if the screen changes before the key is written, the old click or Esc does nothing. For a
permission read from the screen, only rows actually drawn count as read. A clipped row
keeps approval in the terminal even after it scrolls away. When the choices and one row
cannot fit together, the whole permission card scrolls, including Open terminal. Permission
choices wrap onto as many lines as they need: the scope of a lasting grant stays readable.

Chat measures a heading again when its text, width, font size, scale or ink changes. An
answer keeps its code-header positions from layout. Copy leaves out only the space Chat
inserted for a header, not lookalike text in a reply. One recorded prompt takes at most
one matching message off the queue, even when later messages have exactly the same text.

Chat uses the same ConPTY and the same verified, incremental transcript reader as Session view.
It adds no API, launch path, or second Claude client. The layout is saved per restorable tab,
with the last explicitly selected layout as the new-tab default in `window.ini`. The message box's
draft is saved with the tab in `terminal-tabs.json` (`draft`: the text, the attached files' paths,
and shell mode), through the same autosave as the tabs, and put back into the box of the reopened
tab, only when that box is empty. It is never sent by itself, and a queued send is saved as its
draft text, never as a send. Drafts and commands waiting in the send queue, or returned unsent
from it, are saved beside it, each apart (`draft.unsent`, in order, each with its text, files and
shell mode; older builds ignore the key), and a relaunch of the tab (waking from sleep) carries
them the same way: they come back as **Unsent draft** bubbles, never joined into the box's text
(review of D4, 2026-12-03: kept only in memory, they were lost on sleep or exit). Attached files that no longer exist are left out quietly; pictures
from the clipboard live in memory only and are not saved. Text is not cut to fit. When the
encoded rows exceed 8 MiB, Switch writes them to one of two files beside the snapshot, then
atomically replaces the small header that says which one to use. It never stages changes in
the selected file. Reads check the size and header again; a missing part is a read error.
The upper limit on a large snapshot is 128 MiB; a larger write reports an error and leaves
the previous save intact. A tab whose conversation has not
started is saved for its draft alone and reopens as a new session with the draft in its box (see
"Window placement and reopening terminal tabs"). A second window's drafts are in its own tabs file
and survive a crash with it. The
drawer's height as last dragged is kept in `window.ini` (`chat_drawer`) and is the height of a
tab's drawer until it is dragged in that tab; the rest of the drawer state stays in memory. The
closed drawer keeps its previous PTY grid.
Terminal layout keeps its normal Session view and controls. F6 switches layouts only after the
command palette is open; a focused terminal still receives its ordinary F6. Ctrl+Shift+E remains reserved by the window
and toggles the drawer in Chat.

**What counts as ready.** The screen is what the next key meets, so the screen decides (decided
2026-11-27, after 0.1.2 refused nearly every send; the owner: "zero instances where I have to open
the terminal"). Ready is the CLI's input shown idle: the live cursor's input row (`❯`, or `>` right
under the input box's rule where Claude Code draws without Unicode; boxed rows too) visibly empty,
SGR-faint placeholder and suggestion characters aside; no working line (the interrupt hint in the
rows under the input, or the CLI's own spinner line right above it: never those words in an answer);
no recognized menu, question, permission prompt or alternate screen; bracketed-paste mode; and at least
750 ms without terminal output or input. A message Chat just submitted must have shown first (newer
output, or five seconds). The transcript only hints: it shows no completion for a resumed session,
its last record after an Esc reads as a running turn, a call cut off by the program's end stays
pending in it until the next prompt (below, "A call that was cut off"), and a command or a key in
the terminal leaves it stale. It still says a turn runs (a newer prompt with no end, a pending tool) while the screen
does not show an input at rest, and a newly observed `end_turn` still makes a quiet demo or test
screen ready. The OSC title is no protocol: explicit busy labels only veto a send. A successful
write only means input was handed to the terminal, and there is still a race between observing the
PTY and writing it.
While a turn runs (and the text is no command, which is refused then) the round Send button is a pill
reading "Queue", since the message waits in Claude Code's queue; the click is Send's, unchanged. The
toolbar keeps room for the wider pill at all times, so a turn starting never restacks it.
While a turn runs and the CLI's input reads visibly empty, Send types the message into it as
**Send now** does (below), and Claude Code hands it to the running turn as when typed in the
terminal; the box is free for the next message once it went. Into a running turn Enter goes only
once the input row shows the message (as for several lines), so a permission prompt or menu drawn
between the paste and Enter never gets it; the input may show the text or Claude Code's paste
marker (`[Pasted text #1]` for a long single line), and a call the turn records meanwhile does not
stop it. Such a send leaves the turn as the transcript shows it (Claude Code records the message in
that turn, never as a new prompt), so Stop stays available. Whether a send goes into a running turn
is read from the gate when its first key is written, not from the button: Send now into an idle
input (no turn, or one that ended while the draft waited) is an ordinary send.
A call the turn runs does not hold the message back once the screen shows the CLI's working line
and the call has been pending for 750 ms (a permission prompt is drawn as soon as its call is
written): Claude Code queues a message typed during a running command as at any other moment of
the turn (decided 2026-11-28 with queued messages, below). Within that moment the draft is held,
and goes into the turn by itself, under Send now's checks, once the call counts as running (or as
an ordinary send if the turn ends first). While a call is pending a message that a prompt drawn in
the same instant would take as its answer (one character, or a number of up to three digits) is
held until no call is pending. A command or the override is then refused as during any running turn, not as an answer
Claude Code may wait for: a permission question has no input box and is read first.
While messages wait in Claude Code's queue, its exact "Press up to edit queued messages" hint
reads as empty input when drawn faint (SGR dim). It is neither a draft echo nor a prompt
suggestion. With no dim attribute the same words count as text: Chat cannot tell them apart
from typing. An empty input during a turn can take another queued draft, but it does not make
the turn idle or let a slash command through. Esc (Stop) still interrupts the running turn;
Claude Code then sends the queued messages as the next turn (recorded from 2.1.332).
**Queued messages.** A message whose Enter went into a running turn waits in Claude Code's queue
(the screen shows it with "⎿ Queued · ctrl+x ctrl+s to send now" under the queue) until Claude
Code hands it to the turn at its next step, recorded as a `queued_command` (a prompt "during a
turn"), or sends it as the next prompt when the turn ends or is stopped. Until the transcript
shows it, Chat shows each such message as a quiet bubble at the end of the conversation, in the
order it was sent, with "Queued — waiting for its turn" under it (`chat/queued.rs`). Such a bubble
is a preview, not the message as it will stand: one muted line, its spaces and line ends made one
space, cut at the bubble's width, outlined on the page. It is not rendered as Markdown (review of
2026-12-02, kept on purpose): it already changes look when the transcript shows the message and
the message's own bubble takes its place (lines, full text, the tint, rendered for eligible web
links and code), and the queue's rows are one line each, with no room for a code box or a
second line. A bubble goes
with the first prompt after its Enter (the transcript's length then) that reads the same,
spacing aside (or the same after attached paths or picture markers), each prompt taken by one
bubble in order; at an idle input Claude Code's queue is empty and what is left goes; another
session's transcript or an ended program forgets them. Under the bubbles,
**Send now** (Send all now for several: Claude Code hands its whole queue in at once) writes
Claude Code's own `chat:sendNow` key, Ctrl+X Ctrl+S, the key the screen names. With its input
empty it hands every queued message to the running turn at once, moving a running command to the
background (its call's result says so) and stopping nothing (recorded 2026-11-28 from 2.1.332,
`recorder compat` script `queued-now`; Ctrl+Enter is bound to the same action but a terminal
cannot always tell it from Enter, and Ctrl+X Enter is `chat:queueSubmit`). Chat writes those two
keys only while the screen names them under the queue, the gate reads the turn running with no
card, prompt or menu up, the input reads empty (with text on it the same key sends that text too)
and no other keys of Chat's are on their way; it never types a queued message again or takes one
off the queue. While the keys' result is not in the transcript the button reads "Sending now…"
and takes no click, for five seconds at most. A draft held in the box (above) is not in Claude
Code's queue and has no bubble. A draft that only has to wait is held, not
refused: a running turn whose input does not read empty, a prompt the CLI is still
drawing, a command's output, a new chat's transcript, a picture while the input is not empty. It is
locked (text and attachments) until it sends or is cancelled, and goes out by itself, also in a
hidden tab, once the input is idle. **Send now** can skip the quiet wait at a visibly empty
input. It cannot type into an unreadable screen, even if the transcript has no pending tool.
The cursor and the empty input must be in the same box. An empty first row does not count
if more of a draft follows it. The dim queue hint is not an echo or a suggestion; when it
says Enter edits the selected message, the queue has the keys. Refused with a reason are
what waiting cannot fix: text already on the CLI's input, a card that wants an answer first, an
unverified session, an ended program.
Interrupted before any answer, Claude Code 2.1.332 takes the turn out of the conversation and puts
the prompt back on its input, where it would block the next send. While that input shows exactly
the message Chat last submitted, with no working line and no terminal input since, Chat empties it
with Ctrl+U (one line a key, each after the screen showed the one before, two seconds a key, forty
keys at most) and puts the text back in the message box; pictures have to be pasted again. Once
the input reads empty the text comes back when the screen goes quiet. While output keeps coming
(a turn starting by itself, a redraw) one empty reading may be a screen caught half way, so it
takes two in a row, each of newer output than the last Ctrl+U's; without them by the key's
deadline the text still comes back (no Enter went, so it was not sent), with a notice to check
that the CLI input is empty before sending. Every message Chat sent since the last one at an idle
input counts for the match (one sent during the turn does not hide the turn's own prompt), and
other text resting on the input after a Stop is said in a notice rather than left to hold the next
send silently. The take-back starts only when the message box is empty, with no
attachments and no held draft: otherwise the message stays on the CLI input, with a notice to send
or clear it in the terminal (which lets a held draft go, back to the box) and then send the draft.
Text the user typed in the terminal is never cleared, and no text is cleared without a place to go.
A minimized window, an open dialog or another blocking window overlay pauses automatic writes in
every tab. The five seconds Claude Code has to show a pasted message or a typed command on its
input do not pass meanwhile (giving up would leave the text there), nor do an in-place handover's
step deadlines and its automatic Read (see Continuing in place). Only a wait already in progress
can earn this extra time. A goal reminder still expires on time and waits for permission to write
before withdrawing its own text. The gate's other stage deadlines
still run, and a managed `/rename` keeps its own rule. **Cancel** unlocks a held draft without sending. No path
overrides a recognized permission question, a pending tool or a menu. Direct terminal input cancels a queued or staged send, and samples a
transcript byte watermark before writing so a buffered earlier prompt cannot rearm Chat.

**When the drawer opens.** For what Chat cannot read. A pending tool first observed at least four
seconds ago plus 750 ms of terminal silence, or a running turn whose terminal has been silent for
four seconds, with no working line on the screen, no text on the input and no card for what shows:
the CLI may be waiting for an answer ("Claude Code may be waiting for your answer in the
terminal."). Under the working line the same silence is a slow tool. A BEL counts only while the
screen shows neither the working line nor an idle input (an idle input clears the bell). Neither
that wait nor the bell opens the drawer by itself any more: the terminal card shows the screen
instead (below). An unreadable question form also gets the terminal card and says "Answer
Claude's question in the terminal". An unreadable permission prompt still opens the drawer
and says "permission question", and a process exit still opens it. When the drawer opens
for a permission prompt, or a card's answer could not go, or
"Open terminal" on a card or **Answer in terminal** on the terminal card is clicked, the terminal
takes the keyboard, so the answer can be typed at once; an automatic opening, or a card's answer
that could not go, leaves it with Chat while a key went to the message box within the last second,
the box or a card's field holds text, or the conversation has a selection (Ctrl+C is meant for it
and never reaches the CLI that way). An automatically opened drawer closes on observable turn
progress; a manually opened one stays open, except the one **Answer in terminal** opened (below).
Chat sends dialog keys only after a click (see Questions and Permission prompts), except for the
Reads of the saved file that Switch authorizes, once each, for the first turn of its own in-place handover.

**A call that was cut off.** A call with no result in the transcript reads as pending, and a
pending call may be a permission question. It is not one while Claude Code sits at its idle
input: a call that runs shows the working line, and one that asks has no input box. Yet the
transcript can show such a call for a long time. Claude Code 2.1.332 writes results for the open
calls when a turn is interrupted with Esc (an error result for each, then its
"[Request interrupted by user for tool use]" text: read from its code and from transcripts of an
Esc at a permission prompt and at an MCP call; an Esc at a running command has not been recorded
with its transcript). When the program ends while a call runs
(the window closed, a crash, a reboot) nothing is written; on `--resume` it gives the call the
result "[Tool call interrupted: the session ended before this call's result was recorded …]" and
a "No response requested." answer in memory, draws "⎿  Interrupted · What should Claude do
instead?" under the call (as after an Esc), and writes both to the transcript only with the next
prompt. Until then every restored tab whose turn was cut off mid-call has a transcript that ends
with the call (screen report of 2026-11-29). The idle input was ready all the same, but Chat's
own first key unsettles the screen for a moment, and in that moment the gate fell back on the
transcript: "Claude Code may be waiting for your answer in the terminal". A command was refused
with those words, and a message of several lines or with a picture stopped between its paste and
its Enter, leaving its text on the input.
So Chat notes the call the screen showed to be over (`Chat::call_over`): the pending call, known
for at least 750 ms, while the input read idle (quiet, visibly empty, no working line, no menu or
prompt). That call then counts as not pending (`Chat::pending_call`) for the gate, for the
checks before a send, a command, the override and a take-back, but only while the screen still
shows the CLI's input box (`screen::at_input`: its rule, the mark under it and the rule that
closes it, the cursor in it, empty or with text) and no working line. The box itself has to
show: the cursor readers alone take an earlier prompt echoed in the conversation for the input,
as above a permission prompt too tall for the terminal to show its footer, which no card reads
(a boxed input of an older renderer has no such rules and is not taken for it either). A
permission prompt, a question, a menu, the "Recently blocked" list or the alternate screen makes
the transcript's word count again, so Chat stops as before, and so does any screen without that
input box. A working line, a permission prompt, a question, a menu or the "Recently blocked"
list (on the screen or as a card), another pending call, another transcript or a followed
session drops the note: the call has to be seen over again at the idle input. The steps between
a paste and its Enter (several lines, a picture, a command's echo) go by the note alone, since
one frame caught half drawn must not end them with the text left on the input: each has its own
checks (no prompt, question or menu, no working line, and the input showing exactly what Chat
wrote before the next key). A matching choice in Rewind or matching text in an agent's
input cannot confirm a paste into main. Chat reads a wrapped echo from the input mark
through the last row, preserving spaces within rows and literal `❯` or `│` in the text.
It looks for the working line above the box and interrupt hints below it, even with a tall
draft. A screen that stays unreadable for 750 ms reads as "may be
waiting" and ends them as before. A call first seen less than 750 ms ago is not noted (it may
still draw its prompt): at an idle input a draft is held and a command waits for that moment,
rather than pasting ahead of an Enter that would be refused, and goes by itself once the call
is noted; the override and a take-back are refused meanwhile. The shell manager's one key and
the end of a rename notice read the call the same way; the automatic handover does not (its
sample is read from the file by a worker, with no screen to go by, and it starts unattended).
The conversation still shows the call as running until Claude Code writes its result.
`screen::interrupted` (the "Interrupted ·" row above the input, used to release a draft held
across a Stop) never matched Claude Code's row, which has a no-break space before the word; it
does now. A screen report says whether the pending call counted as over.

**A second opinion** (`view/chat/cli_state.rs`). "May be waiting" is a guess from a silent terminal, so
Chat first asks the selected CLI for `claude agents --json --all` under the same account. It holds the
guess back for two seconds at most. Only one running interactive entry with this session ID counts.
If `busy`, Chat waits 15 silent seconds and checks again. If `waiting`, the card can name a known
reason. Any other answer leaves the guess as it was. Once the terminal draws again, the answer
expires four seconds after the request.

**The terminal card** (`view/chat/terminal_card.rs`). While Claude Code may be waiting, the bell
rang, an unreadable question or permission prompt is shown with the drawer closed, or a send is
refused because the screen cannot be read (the check, prompt, input, menu and full-screen
refusals, while the gate is not Ready), and the drawer is closed and no question card shows the
prompt, a card above the message box shows the part of the live screen that matters, with the
cause as its title. Its rows: from the last row within the bottom 16 rows with text whose column 0
is Claude Code's bullet (`●`, or `⏺` on renderers that use it) down to the screen's last row with
text; without such a row, those 16 rows. A running call's bullet blinks, so its row also counts
while the bullet is off: columns 0 and 1 blank, `Name(` from column 2, and under it the call's
`⎿` row or the working line (a 2.1.332 recording caught it off). They are read from the screen's cells each tick (colours
and attributes re-encoded as SGR) and laid out with the same grid renderer as command output,
in the terminal theme's colours at full strength; one terminal row stays one card row, the text
shrinking to fit the width down to 9 px, past that cut on the right. The card takes at most 60%
of the conversation's height and follows the screen while it stays. It only looks: it never
writes to the terminal and takes no key. **Dismiss** hides it until its cause is gone.
**Answer in terminal** opens the drawer with the keyboard; that drawer closes by itself, and the
keyboard comes back, once the cause is gone by the automatic drawer's rule (no reason left, or
one a card in Chat answers: a question, a request, a menu, a slash command; for a refusal, the
screen readable again), unless the user resized, closed or reopened the drawer, or typed in Chat,
since the click. The card goes once Chat can read the screen again or the terminal is in view. Stop sends Escape at most once per freshly
verified active turn.

**Text before a waiting card** (`view/chat/screen_context.rs`). Claude Code can draw its reply
and a waiting question before it writes either to the transcript. While a question or a
screen-read card waits, Chat looks up from the card's top rule for the latest visible assistant
prose block. It needs Claude's column-zero bullet and stops at a user prompt or a CLI status
bullet such as "Updated plan". A bullet followed by a `⎿` result isn't prose. It does not copy
the user's echo, tool output, the working line, or the dialog itself. It looks back at most 48
screen rows and shows at most 10 rows and 1,600 characters, further limited by the window.
The excerpt is literal text, without control or bidi override characters, links, or Markdown
rendering. "From terminal · Not yet in transcript" marks it above the card. It never becomes
a conversation item, a prompt, or input to the CLI. If the terminal card has that same block,
its grid starts below it instead.

The excerpt is omitted when it matches assistant text in the current turn, including the
transcript's parsed text (fences without their language, reference labels, wrapped table cells).
Record arrival alone doesn't tell which text the excerpt is: older assistant prose, tool,
queue and notice records do not replace it. A confirmed match is remembered for that turn and
assistant item through redraws; changed text is checked against that item again, not matched
just by a shared prefix. The transcript is
drawn normally and the excerpt is removed, not appended or duplicated. The excerpt goes when
the card is gone.

**Command results and shell mode.** A `<local-command-stdout>` (or `-stderr`) record becomes a finished
row named after the slash command before it, and `<bash-input>` with its `<bash-stdout>`/`<bash-stderr>`
becomes a "Shell" row (`! command`). Both are quiet tool rows (see the conversation look above). A
one-line reply of at most 140 characters ("Set model to …", "Settings dialog dismissed") sits on the
row as its target and opens on a click like any tool. Longer output and shell output are a card
under the row, open at first and folded by a click (no output, one line); a shell
command whose output is only stderr is a failed row. Output is cut at 60 lines or 6,000 characters,
escape sequences and surrounding blank lines removed, the first line's indent kept
(`transcript/local.rs`); beside that plain text the core keeps the output with its escapes, up to
64 KiB (`/context` colours each cell of its grid). The card draws that copy as the terminal draws
it (`view/ui/grid.rs`, cmd-output): fed into an off-screen `mdshared_term` screen as wide as the
box and painted with `termview` in the terminal's font, cell grid and theme colours, so
`/context`'s grid and the legend beside it line up and keep the colours Claude Code recorded.
Some transcripts have a plain `/context` result; Chat does not guess missing colours. Text the
program gave no colour is drawn part way to the background, as other tool output is muted.
Only text, line ends, tabs and SGR reach the emulator (other escapes and control characters are dropped, so
output that moves the cursor or clears the screen still reads top to bottom); lines wider than
the box wrap; selection and Copy give the grid's plain text. The Session view draws it the same
way. Without the escaped copy (older records) the plain text is drawn in the same grid. They never count as pending calls. Interactive panels that print their
result the same way (`/context`, `/usage`, `/config`, `/mcp`) get the same row; a command that
printed nothing shows no row and does not lend its name to the next output. `!` typed into the
empty box turns the composer to shell mode, as in Claude Code (a `!` mark before the text; Backspace
in the empty box or a click on the mark leaves it). The command goes as `!command` pasted into an
idle input only, one line and no attachments, and Enter only once the cursor's row reads
`! command`: Claude Code 2.1.332's source switches an empty input to shell mode when text starting
with `!` reaches it, but how the screen shows that is not recorded yet (`recorder compat` script
`shell-paste`). Without that row nothing more goes and the text-on-the-input notice shows
(`chat/shell.rs`). The mode ends with the send. A wrapped command is read from the `!` row
to the closing rule, with the cursor on its last row. Spaces inside each row must match;
`echo a b` cannot be confirmed by `echo ab`. A draft whose text starts with
`!` (pasted, recalled, set by code) turns the box to shell mode with the `!` as its mark, as Claude
Code would take it; one sent that way is first shown so, with a notice, and goes on the next Send.
Shell mode with no command yet counts as a draft: the in-place handover, text a card leaves for
the box and a message given back after a stop wait for it; the suggested next prompt and a start
under a new session's box (clicks of the user's) leave it.

**Attachments and slash commands.** A slash command run from the message box takes the attached
files after it as argument text: `/cmd <args> <paths>`, a path with spaces in quotes, as a plain
message puts them in front. A pasted picture is first saved as a PNG file in `claude-switch-pictures`
under the temporary folder (on Linux in `$XDG_RUNTIME_DIR` when set; elsewhere off Windows the name
ends in the user's id, and the folder is that user's alone; files over a day old are removed at the
next start) and passed by that path. Claude Code's own commands whose argument is not free text (`/rename`, `/model`, `/add-dir`, `/resume`, `/clear` and the rest of
`CLI_COMMANDS`) refuse attachments, because the extra text would change what they do: "This command
takes no attachments: /name would use them as its argument." Skills, plugin and custom commands
take them, and so do the built-ins that take free text for the model: `/btw`, `/goal`, `/plan`, `/compact`, `/init`, `/recap`, `/insights`, `/bug`, `/feedback` and `/ultraplan`. A shell line (`!`) still has none, and plain messages and the `@` file list are unchanged.

**Slash commands.** An initial `/` opens Switch’s list, never writes a bare slash to the PTY.
The list filters a reference catalog of built-ins and read-only names and frontmatter descriptions
from the selected account, the launch folder’s `.claude` directory, and installed plugin caches.
It does not execute plugins or mirror CLI policy, and caches the scan for the tab. Stars persist in
`window.ini`. Use ↑/↓ to choose, Tab to fill, and Enter to run. Model and Effort offer inline choices
and toolbar menus; Model can also open the native picker. Model, effort and context labels use
reported values, not clicked values. Effort is, in Claude Code's order: `CLAUDE_CODE_EFFORT_LEVEL`
in the tab's environment (it outranks `/effort`), else the newest "Set effort level to …" reply in
the transcript's `<local-command-stdout>` records, whoever typed the command (a newer "Set model to
…" sets it back), else the tab's `--effort` flag, else `effortLevel` in the project's
`settings.local.json` and `settings.json` and the account's `settings.json` (read once when the tab
opens, never written), else the model's documented default, marked "(default)"; unknown stays
blank. Per-model `modelSettings` and managed settings are not read. The Model chip names the
newest "Set model to …" reply, else the transcript's model, else, in a new chat that has none yet,
the model Claude Code's banner names (the header over the chat, read once from the screen after a
frame while nothing else names a model), else the model the tab was launched with (`--model`, the
account's `ANTHROPIC_MODEL`, `model` in the project's and the account's settings, read once when
the tab opens: a JSON tab has no banner), else "Model" (owner, 2026-12-02: a new session's chip read
"Model ▾" under a header that named Opus 5.5). The banner's model speaks only for the reading of the
transcript it was read in (after `/clear` the new chat's banner is read again), and the launch's
model only until a model was reported or named in the tab: after `/model` and `/clear` neither
names a model that may have changed (review of `round3`). After a `compact_boundary` or
compact summary record, Context reads "<postTokens> after compact" from the boundary's
`compactMetadata` ("— after compact" without it) until the next answer reports a size; the Session
view's "Context now" does the same. Direct slash commands need a
verified, quiet, visibly empty CLI prompt, no active turn or blocking interaction, and the same
terminal mode checks as Send. Chat writes command text first, and only writes Enter after seeing
the exact text on the live input row, within five seconds. Compact and Clear (including Clear aliases)
ask for confirmation.
**CLI menus.** Menus, pickers and dialogs used to stay in the drawer. The owner gave that up with
item 42's reason ("give that up, otherwise all I see is that chat has stopped. convenience trumps").
Any menu whose footer (an "Esc to …"/"Enter to …" hint, or arrows with navigate/select/choose) is the
last row by the input shows as a card when no question or permission card covers it: its title row
and its numbered choices as buttons, answered like a question (arrows, then Enter once the screen
shows the highlight on that row with the same title and choices); the step ends as soon as that
menu is gone. Esc is offered when the selection footer ends in "Esc to cancel", even when the
hint wraps onto a separate row. A menu without numbered rows is a "Claude Code panel", read from its own top: under the
nearest full-width solid rule above its footer, without the settings dialog's tab row ("Settings
Status Config Usage Stats"), whose selected (inverse) tab becomes the card's title. A panel taller
than the terminal has no rule on screen; it is then read from the top of the screen, unless the rows
above its footer show conversation (a `❯`, `●` or `⎿` row), when only its last 14 rows are. The card
grows to fit, up to its usual cap, and names the rows it has no room for. Its rows are read-only (a usage row,
block characters then "N% used", drawn as a bar in the theme's colours; a row starting with a spinner
glyph keeps it in the working line's fixed slot, as every copied CLI row does), with Close (Esc) when
its footer offers Esc and Open terminal otherwise; while it is up the composer says "Close Claude
Code's panel above to send." instead of notices about the terminal's prompt. While a
card shows a menu, sends are refused with "Choose in Claude Code's menu above" and the drawer stays
closed; a slash command no longer opens the drawer by itself. A menu that may be a permission
prompt never shows as a menu card: within 24 rows of its footer a "Do you want to"/"Would you like
to" row, "Tab to amend", "don't ask again" or "tell Claude what to do", or Yes and No choices over
"Esc to cancel". Only the menu's own rows are read for these: those below the nearest rule above
the footer (the CLI draws its prompts and menus under one), so the same words in the conversation
above do not count; with no rule in those 24 rows, all of them do. A question form has its own
positive screen shape (see Forms), so words in its question do not make it a permission prompt.
Otherwise, unless a transcript question card answers the menu, the gate treats it as a permission
prompt: one Chat recognises gets a permission card (see Permission prompts), one that only looks
like a prompt is left to the terminal (drawer, notice). The list of calls auto mode blocked
(/permissions › Recently blocked, footer "r to retry · Enter to approve") is no menu of choices:
Enter on a row marks that call for approval, so it has a card of its own (see Denied permissions).
Its footer can sit just above a still-visible input box and background-agent list, with other rows
between (a notification; mid-turn the working line, its tip, todos, a queued message, none of them
recorded under the list, so up to eight rows are allowed), or with no input box at the bottom of
the screen, where it is always the dialog's. Claude Code draws one of three lines there (read from
the dialog's code in the 2.1.332 program; only the first is recorded). With the keys in the list,
the list's own hints: "↑/↓ to navigate" only while nothing is marked, "r to retry · Enter to
approve" while the highlighted call can be marked here, then "Esc to close", "Esc to approve n
blocked", "Esc to retry n blocked" or "Esc to tell Claude next prompt". With the keys on the tab row
(Up from the first call), or on another tab of the dialog, the hints Claude Code gathers itself:
other keys before the same Esc hint ("↓ to navigate · ←/→ to switch · Esc to approve 1 blocked";
the Allow tab's "←/→ to switch · / to search · Enter to select · Esc to close" is recorded), or Esc
alone when they do not fit. And for a moment after one Ctrl+C, "Press Ctrl-C again to close", which
says nothing of Esc although Esc still applies the marks. That line also holds Chat on Allow
and the other tabs. The card offers marking keys only when the list, not its tab header, has
focus. The marks, the count below the calls and Esc's stated action must agree. A preview
with rows hidden above or below cannot be marked, even if its key hint no longer fits.
Below about 58 columns Ink word-wraps the
line at any space, mid-hint too. So the footer is read by its words: from a row, up to six rows are
joined until they read as a whole footer (any hints of the shape "keys to do something", then one
of the four Esc hints; or the Ctrl+C line), wherever the breaks fell, and only a footer that ends
where the live one would (those rows above the input box, or the last rows of a screen without one)
counts; higher up it is conversation, such as Claude showing a recorded screen. While the
highlighted call cannot be marked here (its command does not fit: "This row can't be approved here:
this terminal is too short to show it"; a withheld input; a refusal), and while the tab row has the
keys, the footer has no `r` or Enter. It is still the list's when it offers Esc to approve, retry
or tell Claude, words no other screen uses, or, offering only to close, when the list's own rows
are right above it: past the highlighted call's preview (everything between its two dashed rules,
up to 14 rows, where Claude Code also writes why a call cannot be marked), a numbered `✘`/`✔` call
(with `↑` or `↓` in front when more calls are hidden that way), "Esc will …", the note, or a line
saying a call cannot be marked, cut with `…` or not, within 24 rows (a reason wraps in its own
column, onto many rows on a narrow terminal). A last line in words Chat does not know is taken for
the list's too when it stands alone right under such a preview with the list's rows above it, so a
footer a later Claude Code rewords still holds every key: as the dialog under its tab row, else
with the notice for a line Chat cannot place (a reply that shows the list and goes on in prose has
the same rows; under Claude's `●` it is conversation). Its card reads only a list whose footer
offers `r` and
Enter and whose every row it knows; any other is held all the same, through a plain panel without
choices. A generic panel withholds choices and Esc for the list's own words ("Enter to approve",
"Esc to approve", "approve n blocked"), not for others such as the goal proposal's "then approve",
and whenever its numbered rows start with `✘` or `✔`, unless it is a question Claude asks: blocked
calls are never plain choices. Above
an input box a footer is passed over as conversation text (an answer quoting it) only on positive
evidence: a row only the conversation draws (an input mark, Claude's `●`, a result's `⎿`) or a
solid rule between it and the dialog's tab row, outside the highlighted call's preview (the rows
between the two dashed rules nearest the footer, and any row drawn after a `│`), or a visible tab
row with another tab selected, or with none highlighted, under a footer that only closes. Marks
made in the list stay while the user looks at another tab, and Esc there applies them: a footer
offering that under a highlighted other tab is the dialog too, and holds every key. The tab row is
"Permissions" with Allow and Deny, on that row or the rows right under it (below 80 columns Claude
Code wraps it tab by tab), or, cut, with Recently blocked highlighted, and with no full-width rule
between it and the footer (a tab row quoted higher up, over a live list whose own tab row is cut
past knowing, is not this list's); with none the search stops at the nearest full-width solid rule,
which may be the dialog's own top. The highlighted tab is the one drawn inverse, or, while the tab
row has the keys, on a background colour. Without such evidence it is the dialog when its tab
row shows or when the nearest
row above the footer is one of its own (a numbered `✘`/`✔` call, "Esc will …", a dashed rule, the
note, a line saying a call cannot be marked): a list taller than the screen puts its tab row and
note into scrollback, and a narrow terminal wraps the tab row and note (read with their rows
joined). Otherwise it cannot be told (a long reply quoting the footer with its `●` scrolled off, or
under a Markdown rule drawn full width), and Chat still holds every key, with a notice of its own:
a line like the list's footer is just above the input, perhaps quoted, and Chat cannot tell which;
if no list is open, send that message from the terminal, and Chat sends again once Claude's answer
has pushed the line up. A terminal so short that every row from the top of the screen down to the
input box has text (at most a footer's six rows and the eight under it, none a row only the
conversation draws or a solid rule) and whose top row is in the footers' words only is held too, with its own notice to make the terminal taller
or send from it (`BlockedSeen::Cut`, `Reason::ShortTerminal`; review F19 of 2026-12-01): a closed
drawer dragged small keeps its terminal that size, and the footer's last row alone ("approve ·
Esc to close") is no footer, with the list's rows in scrollback, so the screen would otherwise
read as an empty prompt. No recorded screen is held; such a screen of the conversation costs a
send, never a key. Not recorded at that size.
A generic card (a question or a permission prompt) presses no key while
that footer, wrapped anywhere, is where the live one would be; only the list's own card, which
checks what it painted against the screen, sends keys then. Stop, Chat's generic Escape and every
other Esc Chat writes on its own also refuse while any rows anywhere offer "Esc to approve n
blocked", "Esc to retry n blocked" or "Esc to tell Claude next prompt", wrapped at any space and
even quoted, or while a row starts as the line under the list's calls does ("Esc will approve 1
blocked call", "Esc will retry …", "Esc will tell Claude about …", cut with `…` or not), which
shows whatever the footer says; the notice says such a line is on screen, perhaps quoted, and to
press Esc in the terminal if meant. In either layout the live footer blocks ordinary Chat sends and
Stop, even when the card cannot read the choices or is disabled. During a redraw, before the footer
is there, the tab row with Recently blocked highlighted and the note under it hold every key (the
note read until its rows say it whole: a line over it saying the marks were cleared takes the blank
row between it and the calls). Tests lay the list out by hand for every width from 20 to 60
columns, and as the dialog's code lays it out for every width from 24 to 100 (the tab row wrapped
tab by tab, reasons wrapped in their column, more calls than are shown, a long command, the lines
saying a call cannot be marked, each of the three footers, with and without the input box and a
running turn's rows under it), and no other recorded screen is taken for the list. Of all those
only the wide list with the keys in it is recorded; the rest is to be recorded (TODO.md).
A hand-built 20-column case splits the focused tab's name across two rows; how Ink lays
out the chip at those widths still needs a recording.

**Questions.** Claude Code 2.1.332 writes an `AskUserQuestion` call to the transcript only once it
is answered or declined (checked with copies of the transcript while a question waited 30 s; a
`Write`, `Bash` or `ExitPlanMode` call is written at once). So while a question waits the screen is
all there is, and it shows through the question card read from the screen: "Claude asks", the
question's text (every row between its header and its choices), and each choice with the
description the screen shows under it. Forms also show the tabs and the terminal's final review
(see Forms). A click moves the highlight and
presses Enter under the menu card's checks; a box is ticked the same way. The working line reads
"Waiting for your answer" while that card shows, whatever the transcript says. The user's own answer goes
through the card's field while the question's "Type something" row is as the CLI first draws it
("Type something.", or "[ ] Type something" in a multi-select): arrows to that row, the text only
once the screen shows the highlight there, and Enter only once that row reads exactly the text,
the rows it wraps onto included ("4. my own answer"; recorded 2026-11-27, also without Unicode). In
a multi-select the row's box ticks itself as text is typed and Enter would clear it again, so the
step ends once the row reads "[x] text" with its tick, and the form's Next or Submit row sends it.
A text starting with a digit is refused (digits pick choices), as is one with control characters;
a row that does not show the text within two seconds stops with a notice and no Enter. Text
already typed on that row is a choice like any other and is not edited from Chat.
A pending `AskUserQuestion` call that the main transcript does hold is shown as a card built from
the call's input (header, question, options with descriptions), never from the screen. A lone
single-choice question is answered by one click: before any key it requires the live screen to show a menu footer,
the question text, and every option as `n. label` in order, followed only by "Type something" and
"Chat about this", and not to look like a permission question. It moves the `❯` highlight with arrow
keys, and writes Enter only after newer output shows the highlight on the chosen row. A typed answer
is written on the "Type something" row and Enter follows only once the screen shows that text; an
answer starting with a digit is refused, since that row shows no field of its own and digits pick
choices.
"Chat about this" chooses that row and puts the card's text in the composer: once Enter went, the
text is kept (the composer's notice says so) until the composer is empty and nothing is being sent,
whether the call resolves, the prompt closes or the step stops; it never replaces a draft. Only a
question or permission card has a field: when none shows, the card's field gives the keyboard back. Every step has a two
second deadline; a mismatch, timeout or a question still open eight seconds after Enter stops, says
why, and opens the drawer. While the card can answer, sends are refused with "Answer Claude's question
above" and the drawer does not open by itself; the working line reads "Waiting for your answer".

**Keys and a new card's first moment.** A card that takes the composer's place ignores clicks and
keys for its first half second (`ARM_DELAY`; "Just appeared — wait a moment."), so that a click or
Enter meant for what was there before answers nothing; the list of blocked calls has its own rule
(below). Tab, Shift+Tab and the arrows walk its controls, and Enter or Space acts only on a control
the user has walked to; Enter before that only says so. Several quick clicks on a multi-select read
from the screen are written one after the other: at most 16 wait, five seconds each
(`QUEUE_LIMIT`, `QUEUE_WAIT`); one that cannot go is said, not guessed.

**Previews** (2026-11-28, `question/preview.rs`). An option of a question may carry a `preview`
(monospace text: a mock-up, code, a layout); the terminal shows the highlighted option's preview in
a box right of the choices. Chat reads previews only from the call's input in the transcript
(`QuestionOption::preview`: plain text, escape sequences and control characters other than tab and
line break dropped (absent or `null`: none), cut at 8,000 characters or 200 lines with a line saying so), never from the
screen. The card built from the call shows the preview of the option under the pointer, else the
one ↑ and ↓ moved to (whether or not the field has the keys; they write nothing), else the first
option that has one; an option without one says so. It is drawn with the command output's grid
renderer (`view/ui/grid.rs`): the terminal's font, cell grid and theme colours at full strength on
the terminal's background, the text smaller to fit the widest preview line down to 9 px, past that
wrapped. Beside the choices when the card is at least 720 px wide inside (56 % of it), under them
otherwise (the narrowest window). It is as tall as the tallest of the question's previews, at most
16 rows, so the card does not jump as the pointer moves; a short window cuts it to 10, then 5 rows
before the question is cut, and the wheel over it scrolls a longer one. A drag selects (the
selection scrolls on past its edges); Ctrl+C copies the selection, Copy the selection or the whole
preview, as plain text (a wrapped line as one line); a press anywhere else, or another option's
preview, drops the selection. The pane only looks. When Chat reads a question from the screen (the
menu card, and every check before a key, from the same reading the card was built from), a box
beside the choices
is left out first (`screens::side_box`, `question_view`): a top-left corner and rule at column 12
or further right, its side down to its bottom corner on every row, text left of it, and a menu
footer under it; the cells right of its column on its rows, and on the "Notes: press n to add
notes" row under it, are blanked in a copy of the screen (cursor and key modes kept), so its rows
no longer run into the choices and the question.
Recorded from Claude Code 2.1.332 (`recorder compat` scripts `preview` and `preview-form`,
fixtures `preview_*`): the box starts at column 34 of 100, on the first option's row, as tall as
the preview; an option without one shows "No preview available"; the footer adds "n to add
notes". Such a question has no "Type something" row, and its "Chat about this" (under the rule)
has no number: the menu reader passes that rule when only that row is under it and reads the row
as the menu's last entry, walked to like any other (one Down below the last option). While it is
current the last option keeps its own `❯` in the same colours and weight; that row shows a `❯`
only while current, so its mark wins (recorded, fixture `preview_chat`). So a card for such a question has no field
(the other questions of a form keep theirs), and a typed answer for it stops before any
key. Notes (`n`) are left to the terminal. Whether the transcript holds the call while the
question waits differs from run to run (two tries of the same recording: once it did, once not):
Chat shows the card built from the call, with its previews, whenever the call is there, and the
question card read from the screen (choices, "Chat about this", no preview) otherwise; the check's
`asked` key accepts either.

**Forms.** Several questions, or a multi-select one, are a form (decided 2026-11-27: it was the main
reason to open the terminal). With the call in the transcript, the card shows all its questions at
once, one under the other (first it paged through them under a row of tabs, with a review step of its
own). Each has its header, its choices (round marks for a single choice, tick boxes for a
multi-select), its own preview pane when its options have previews, and otherwise its own field for
the "Type something" text. **Submit answers** stands in the card's foot, which stays in view while
the questions scroll. Enter in a field goes to the next field and never submits; Ctrl+Enter submits
from anywhere in the card. Nothing reaches the terminal before Submit, and nothing is
picked for the user. Submit first checks the card: every question answered, a single choice by one choice
or one text, texts short, without control characters and not starting with a digit; otherwise it
marks every question still open, scrolls to the first one at fault and says why. When the questions
of a waiting card change (the screen's reading replaced by the call's), picks and texts are kept only
where the question and its labels match exactly; any other has to be answered again before Submit
(`Picks::fit`). Then Chat drives the CLI's form one key at a time, each written only
while the screen shows exactly what the key before should have led to, with a two second deadline
per key. A form question is read only as its own screen: right under the rule, the tab row ("←  ☐
Size  ☐ Speed  ✔ Submit  →") naming the form's headers in order, then that question's text and
nothing else, then every option in order (as `n. [✔] label` or `n. [ ] label` for a multi-select),
"Type something", for a multi-select an unnumbered Submit row ("Next" while another question
follows), a rule, "Chat about this" and a menu footer. Two questions worded alike stay
terminal-only. For each question in order: a multi-select ticks or clears each box that differs
from the card (arrows to the row, Enter, and the next key only once that box alone changed), types
the text on its "Type something" row (only while that row holds no text; Claude Code ticks it by
itself) and checks that it shows `[✔] text`, then moves to Submit or Next and presses Enter; a single
choice moves to its choice (or types on "Type something") and presses Enter. Each Enter must lead to
the next question's own screen. After the last question the CLI shows a review with no footer:
"Review your answers" under the tab row, a "● question" and "→ answer" pair per question (a
multi-select's answer is its labels in option order, then the text, joined by ", "), then "1. Submit
answers" and "2. Cancel" as the last rows drawn. Enter goes on "Submit answers" only once every pair
reads the question and the answer the card holds; any difference, a box that did not change, text
that did not appear, the wrong question, or text the user had already typed in the terminal stops
the run before the next key, says why and leaves the rest to the terminal. "Chat about this" and
Esc act on the form question the screen shows. From Claude Code 2.1.340 on the form has no "Chat about
this" (nor has the card then), its tab row starts with "Ask", the free-text row reads "Type
something else", and the review may name a question by its header; the readers take both drawings
(`form_question`, fixtures `ask340_*`). Recorded from Claude Code 2.1.332 (the `ask_*`,
`form_*` and `multi_*` fixtures): a lone single-choice question has no tab row and no review; a lone
multi-select question has both. A call whose input cannot be read stays terminal-only.

Without the call, Chat reads the form's tab bar and options from the terminal. It shows the tab
labels, ticks and current page, but the tabs do not navigate: other pages' questions aren't on
screen yet. Choosing a single answer advances the terminal's form; multi-select choices tick
on that page, and **Next** or **Submit** advances. Chat uses the same arrow and Enter
keys, and waits for a fresh screen with the same form and choice under the highlight before
Enter after a move. A click drawn for an old page does not answer a new one. At Submit the
screen card lists the terminal review's question-and-answer pairs, one per tab; **Submit answers**
confirms only that same review, and **Cancel** uses the terminal's own cancellation choice. A
clipped or changed page or review is not answered by guessing. The footer is read as a block
from "Enter to select" through "Esc to cancel", including wrapped hints. Tests replay the `preview_form_*`
and `form_*` recordings without the transcript call and use a synthetic four-tab screen for the
reported shape.

**Permission prompts.** These used to be answered only in the terminal. The owner gave that rule up
(2026-11-27): "give that up, otherwise all I see is that chat has stopped. convenience trumps". The
safeguards that cost nothing stay. While the main transcript has exactly one pending tool call and
the screen shows a permission prompt (a "Do you want to …" or "Would you like to …" row, then
`1. Yes`/`1. Allow` down to a `No`/`Deny` choice, each choice wrapping onto at most four rows, then
the "Esc to cancel" footer), the card shows
the call as the transcript records it (command, file and diff lines, MCP server and tool), the
prompt's own rows above the question (warnings and countdowns included), the question and the
screen's choices, exactly as written. A command or file text longer than eight lines scrolls in a box
of its own with **Show all**, and a subagent's request has a "Subagent: <name>" badge under the head.
Clicks are answered only if the prompt names that call: the
whole command as whole rows of the prompt (whitespace and wrapping aside), the file's full path or
its path from the session folder, the MCP server and tool, or the fetched address or host, each as
a whole word, never a part of a longer word or path. A choice moves the highlight with arrow keys and Enter follows once the screen shows the
highlight there with the same choices; nothing is pre-selected and nothing is answered without a
click, or a key on a choice the user has walked to. A decline with text uses the prompt's Tab comment field when the footer offers "Tab to
amend" (Tab; the text only once the screen shows the field open on that row, the choice followed by
":", since on a menu row digits pick choices; then Enter once the text is visible), or its "No, and tell Claude …" choice,
whose text then goes to the composer. Shift+Tab is never sent at a prompt. The same deadlines and
fail-closed rules as questions apply. While the card can answer, sends are refused with "Answer
Claude's request above", the drawer stays closed and the working line reads "Waiting for your
approval".

**A prompt the pending call does not cover.** A subagent's prompt, the prompts of several calls made
in one message, and any prompt that does not name the pending call used to stay in the terminal.
The owner decided otherwise (2026-11-27): show such a prompt exactly as Claude Code draws it, so
that what is approved is what was seen. Recorded from Claude Code 2.1.332 (`perm_agent_*`,
`perm_two_*`): a subagent's prompt says whose call it is in its first row ("Bash command · from the
general-purpose agent", "Create file · from the general-purpose agent"), its footer adds "ctrl+x
ctrl+k twice to stop background agents" and drops "Tab to amend" while the highlight is on a
choice that takes no comment; the main transcript holds no pending call then, and may show the turn
as ended. Two calls of one message are asked one after the other, each prompt for one call with no
source in its header, and at the first prompt the transcript holds neither call. At the second
prompt Claude Code leaves its hidden cursor on the first call's output row, fifteen rows above the
prompt's footer (`perm_two_after`), so a prompt is known by its place and not by the cursor: its
"Esc to cancel" footer is the last text on the screen, which prompt text left in the conversation
never is (the input box and its status rows are under it). From Claude Code 2.1.341 on the footer's
hints are in lower case ("tab to amend · esc to cancel"), and a prompt the account could hand to
auto mode has a choice more above No ("Yes, and switch to auto mode · auto mode handles these
prompts for you"); hints are compared in either case (`attention::prompt_footer`). So the transcript
cannot say what such a prompt is for, and the card is built from the screen alone
(`question/prompt.rs`): every row from the prompt's own top rule down to its question (what is asked
for and by whom, the tip, the description, the command or the file's content between its dashed
rules, wrapped at the card's width), the question, the choices as buttons, Esc, and Open terminal.
The top rule is the full-width solid rule the CLI draws over a prompt; a row of the prompt itself
cannot be one, since each starts after a column of margin. The card may take up to 86 % of Chat's
height (other cards 72 %); a longer prompt scrolls (wheel, or the "n more" button), and its choices
take a click only once every row has been in view. A choice also needs the card to have shown that
prompt for half a second, so that a second click meant for one prompt cannot answer the next one,
which Claude Code draws in the same place at once. Every key (the arrows, then Enter once the
highlight is on the chosen row) is written only while the screen still shows exactly the same rows,
question and choices; a prompt that changed gets no Enter, the step stops after two seconds with
"The prompt changed in the terminal", and the card shows the new prompt, to be read again. Esc is
written under the same check, without reading to the end. The gate reports such a prompt as it does
the pending call's card: sends are refused with "Answer Claude's request above", the drawer stays
closed and the working line reads "Waiting for your approval", also after the main turn's end.

A prompt taller than the terminal has its top rule above the screen. The drawer's terminal keeps
the drawer's size while closed, and a Create file with a memory file's content (fifteen lines,
wrapped to about 33 rows, 2026-11-29) outgrew it, so Chat sent the owner to the terminal. Now,
while the drawer is closed, such a prompt gives the terminal 100 rows once, which nobody sees then,
with the width kept so that nothing rewraps (`Chat::make_room`). Claude Code draws its screen again
at the new size, with the whole prompt, and the card shows it under the same checks. For 1.5 s
after the resize the card says it is making room and takes no choice, and the drawer stays closed.
A prompt still cut after that is not grown for again: it goes to the terminal. The terminal keeps
those rows while the drawer stays closed: each resize can make Claude Code draw its conversation
again, which the terminal view's scrollback would then hold twice, so there is one resize per tall
prompt and none back. The record of a grow goes with its prompt, and also when the terminal no
longer has the size Chat gave it (the drawer or the terminal layout sized it since), so the next
tall prompt grows it again. An open drawer sizes the terminal itself and is never grown. Claude Code's warning about where a file tool really writes ("This will modify
<path> (outside working directory) via a symlink", from its first row to the row it ends on, with
"via a symlink" taken in when it wraps onto a row of its own, above the file's rows,
`screens::warning`) is drawn in the warning colour with a bar in the well's
margin. The pending call's own card shows it in a part of its own above the other rows, never cut.
Left to the terminal: a prompt whose top rule is still not on the screen (the card
shows the rows it can read and says so), a row that does not fit the card even wrapped, and a
decline with text (how the comment field draws was never recorded, and the transcript cannot
confirm it for a call it does not hold). The pending call's own card stays as it was where it
applies, and the plan approval is no such prompt (its menu has no "No" choice). Auto mode's first
read outside the working directories is also a permission card: its question says “Allow this read
outside the working directories?” and the one-time Yes is after both No choices. Two identical
prompts in a row cannot be told apart: the first answer then stops after eight seconds with "the
prompt is still open", and the card answers the second on the next click.

**Denied permissions.** A tool call Claude Code refuses looked like any failed call, and the reason
was in the terminal. The owner asked for it to be said in Chat (2026-11-27): what was denied, by
whom, and a way to approve it. Recorded from Claude Code 2.1.332: the `user` record with the call's
`tool_result` carries `toolDenialKind` at its top level, `"user-rejected"` for the user's own No or
Esc (with `toolDenialBeforeRun: true`), `"permission-rule"` for a deny rule (with
`permissionDecision.ruleSource`, seen: `"flagSettings"`) and `"automode-blocked"` for auto mode's
classifier (`permissionDecision.reasonType: "classifier"`); an allowed call in auto mode has
`permissionDecision.decision: "accept"` and no denial kind. The reader keeps the kind, the
before-run flag, the rule's source and the reason on the tool item (`transcript/denial.rs`: for auto
mode the classifier's words after "Reason: ", else the result's first line); a kind it does not
know is kept as "denied", and a failure without `toolDenialKind` is never taken for a denial,
whatever its words. In the conversation such a row reads "✗ blocked by auto mode", "✗ denied by a
rule" or "✗ you said no" instead of "✗ failed", says why when opened, and a folded group counts
"2 denied · 1 failed" apart.
A card under the conversation lists the current turn's denials (`question/denials.rs`): "✗ 2
permissions denied since your last message", each call with its tool and target and one line on
who refused it and what that means (the user's own No needs no approval; a rule names where it
comes from and stays in force until it changes; auto mode's line is the classifier's reason).
"Current" is the turn of the newest prompt in the main conversation, without the calls that a
later call of the same tool and target ran successfully (approved, retried, or allowed the second
time); the next prompt starts over, and a subagent's own denials are not counted (they are in its
transcript). A denial that happens while the tab is open opens the card; ones already there when
the tab opens show as a one-line strip with the count and Show; Hide folds it back to that strip.
It takes the card's place only when no question, prompt, menu or background card wants it, and it
never blocks a send. A count of none is never drawn, on the strip, the open list or the line over
another card, and a card laid out for something that is gone by the time it is drawn draws
nothing (owner, 2026-12-03: momentary permission cards while an agent worked were distracting; one
read "✗ 0 permissions denied"). Its buttons do the least: **Review blocked calls…** (or **Open
/permissions** for a rule) runs `/permissions` as any slash command, under that command's checks; **Ask Claude to
retry** puts one sentence naming the calls that were not auto mode's in the message box when it is
empty (else once it is) and sends nothing.

**"Blocked by auto mode: Run anyway?"** (`question/run_anyway.rs`; Claude Code 2.1.347, since 2.1.353 only
when auto mode gives a reason). The prompt over the CLI's input box gets a card and the needs-you mark.
Ctrl+X O allows once, Ctrl+X Y allows for this session or always (whichever it says), and Ctrl+X D
denies. Chat offers only the documented key and wording pairs actually shown. It requires a fully
visible card and the exact command of the single Bash or PowerShell call auto mode blocked this turn.
Any uncertainty leaves only **Open terminal**. The prompt holds queued messages even with cards off.
These keys come from the documentation. A real recording is pending.

What Claude Code offers for a call auto mode blocked, recorded (`blocked_*`): `/permissions` opens
on its "Recently blocked" tab while there are such calls ("Commands auto mode recently blocked.
Approving adds no rule."), newest first as "n. ✘ what  why", with the highlighted call's command
between dashed rules under the list. Enter marks the highlighted call `✔` and Enter again unmarks
it; `r` marks it `✔ … (retry)` and `r` again makes that an approval; a row under the list then
says "Esc will approve 1 blocked call" and the footer's "Esc to close" becomes "Esc to approve 1
blocked" (or "retry"). Esc applies the marks and closes: "Told Claude it may retry <command>. Auto
mode checks it again; this adds no rule." (a `permission_retry` system record, now shown as a
notice), and for a retry the turn starts at once; for an approval nothing runs until the next
message. The classifier does check again: the retried call was blocked a second time in the
recording. A user's No and a rule's denial are not in that list.
Chat drives that list as a card (`question/blocked.rs`), never as a menu of plain choices (there a
click on a row would have approved it): the tab's own note, the calls with their marks, the
highlighted call's command, what Esc will do, and buttons for exactly the recorded changes
(Approve and Retry now on an unmarked call, Unmark on an approved one, Approve only on one marked
to retry), plus the Esc button under the footer's own words ("Close", "Approve 1 blocked"). A
click on another call only moves the highlight (arrow keys, no Enter), so that its command shows
before anything can be marked. A key that marks, and the Esc that applies marks, is written only
for the list the card painted, row for row with its highlight and command, at least half a second
ago, and while the screen still shows that list; Esc that only closes needs no wait. The whole
list scrolls with the card. While Esc applies marks, only a click on that named button sends it,
never Chat's generic Escape shortcut. A stale card action cannot give the terminal focus here.
A preview longer than eight rows, wider than the card, or already cut by Claude Code is shown
without a button to mark that call. A list Chat cannot read (a call's row that wraps, a mark it
does not know) shows as read-only rows, including the footer, with Open terminal. The dialog's
other tabs (Allow, Ask, Deny, Auto mode, Workspace) are read-only panels in Chat: changing a rule
is the terminal's. While another card has the card's place (a question, a permission prompt, a menu), the
count stays in view on a line of that card over what it asks, in the warning colour; the list comes
back with the strip once that card is gone.

A card answers ahead of a queued draft: the queue waits for the turn to end, which waits for the
answer, and the queued send keeps its own checks. Only an answer whose text goes to the composer
("Chat about this", "No, and tell Claude") is refused while a draft is queued, saying to cancel it
first. While a message is still on its way to the terminal, a card click says so and writes
nothing; the notice goes once those keys have gone (a queued draft is not such keys). In turn, the
queue is not released while a card's answer, a mode change or Ctrl+B is still in flight: the draft
stays queued until it has ended.

**Plan approval.** A pending `ExitPlanMode` call shows its plan as Markdown in the conversation, from
the call's input (cut at 20,000 characters), always open. The card under it offers the plan menu's
own choices, and only while the screen shows that menu: the row right above the choices reads
"Would you like to proceed?", one choice contains "keep planning", and the menu footer is the last
row. The same highlight, Enter and deadline rules apply. "Keep planning" with text uses the Tab field
when the footer offers it, else the text goes to the composer for the next message.

**Permission mode.** The toolbar's Mode chip names the mode from the indicator in the four rows under
the input row ("accept edits on", "plan mode on", "auto mode on", "don't ask on", "bypass
permissions on", "manual mode on"); no indicator under a clean prompt reads as Default, anything
else as "—". No transcript field is used. A click writes one Shift+Tab (`CSI Z`, the CLI's own
cycle) only under the same checks as a direct slash command (verified, quiet, visibly empty prompt,
no turn or pending call, no menu); the next click is taken only after the indicator changed, and a
mode that does not change or cannot be read within two seconds stops with a notice. The chip shows
only where the toolbar row has room.

**Toolbar chips never clip.** Every chip is at least as wide as its label. Effort and Context take
their long forms ("medium (default)", "… after compact") where the row has room, else their short
forms, which are measured too. The layout reserves the widest short forms ("Effort medium ▾",
"Context 999.9k") and puts the two chip groups on two lines when one line cannot hold them with
Attach, Terminal, Details and Send. A test lays out every effort level, mode and Context form from
the 760 px minimum window up at several display scales.

**Settings › Claude tabs › Chat.** Quick commands: the toolbar's left chips (Model, Effort, Context, Permission
mode, Compact, Clear, "/ …") show in the order of seven slots, each a dropdown of the chips plus
None; a chip picked in another slot swaps with it, None hides it. Saved as `chat.chips` (keys in
order; a key from a newer version is kept and not shown). The one-line toolbar reserves only the
shown chips, so fewer chips keep one line at narrower widths. Three own commands (`chat.commands`,
by slot) are text rows, saved as typed whenever the text is a command line (a CLI-style name, a
"/" added if left out, one printable line of arguments, at most 200 bytes). Each set one is a chip
after the others, labelled with its line (or only "/name" when the line is wider than 150 px), drawn
only when it fits whole before the right group; a click runs it as a direct slash command, with the
same checks and the Compact/Clear confirmation. Typing "/" still opens the list with every chip
hidden. "Compact chip runs" (`chat.compactChip`): "Switch handover plugin" (`"handover"`, the default)
labels the chip "Handover" and sends `/switch-handover:switch-compact` to Claude Code as typed, through
the same gate as the other command chips. It requires the plugin in that Claude Code session and
does not open Switch's handover dialog. "Claude Code /compact" (`"cli"`) labels it "/compact"
and sends the CLI's `/compact` as before, with its confirmation. Both labels fit the chip's one
width, so the choice never moves the toolbar. Restore defaults resets chips and commands, not this
choice or the switch below. "Answer menus from the
chat" (`chat.answerMenus`, on by default) off: no card for the CLI's menus, pickers, plan approval
or permission prompts; the gate leaves them to the terminal and opens the drawer as before those
cards. Claude's questions (`AskUserQuestion`) and the Ctrl+B background offer keep their cards.
A two-window save merges `chat` field by field and keeps keys it does not know.

**Esc.** A card's Esc button writes one Escape only under the same checks as its choices: the screen
still shows that question, the pending call's own prompt, or the same menu (a menu Chat cannot read
is matched by its rows) whose footer offers Esc. It then waits as a choice does; a menu step ends as
soon as the menu is gone. Stop keeps its own rule: Escape at most once per freshly verified turn.

**Background controls.** While the only pending call is a shell command (Bash or PowerShell), no
prompt or menu shows, and the CLI's "(ctrl+b to run in background)" row closes that call's own block
(its `Bash(command)` row above it, the input box a few rows below), a card offers Run in background.
The offer stands on the command's own line in the conversation while that line is drawn; the card
offers it only after a frame found the line could not show it (scrolled away, folded into a group).
A new offer is taken to be on its line until then. It used to be laid out as a card in the frame
before its line drew it, and that frame's card, left with nothing to show, fell through to the
denied permissions' strip: for every shell command that ran a few seconds, a card flashed reading
"✗ 0 permissions denied since your last message" (owner, 2026-12-03: momentary permission cards
while an agent worked were distracting). The card draws what layout chose for it in that frame:
with denied permissions, the offer's card carries their count on a line of its own, and if the
offer went back onto its line before the card was drawn, the card draws nothing, never the
denials' strip under that line, which read the count twice with a live Show (review, 2026-12-03). Permission and question cards read from the screen are
not delayed: nothing showed that Claude Code put a prompt on screen for a moment in auto mode.
A click re-checks all of that and writes one Ctrl+B; it is done once the call ended or newer output
shows the call's row followed by "Running in the background", and stops with a notice after two
seconds otherwise. Stop agent goes through the CLI's agent list, the rows it draws under the input
box while background agents exist (`● main`, then `◯ type  description  status`). The card offers
it for an agent the transcript knows (its type and description, not known to have finished) that
the list shows once, running (its status starts with how long it has run), while the input is
clean and empty and its hint row offers "↓ to manage". The keys, each only once newer output shows
what the one before led to: ↓ (the list takes the keys, "↑/↓ to select", highlight on main), ↓ one
row at a time to the agent (the hint then reads "enter to view · x to stop"), `x` (the row reads
"stopped", the hint "x to clear"), Esc (the input has the keys again). Esc there leaves a running
turn alone. Left is never sent: at the input it opens "Background this session?". After a stop
the hint row reads "↓ to resume subagent" and other agents are no longer offered until it offers
"↓ to manage" again. Recorded from Claude Code 2.1.332 (`bg_*`, `agents_*`).

**Messages to a subagent.** With a subagent's conversation open ("‹ Back · its task"), the
message box is that agent's: its edge and placeholder take the agent's colour (the one its sidecar
names, else one of Claude Code's eight subagent colours picked by its type) and name ("Message
general-purpose…"), and Send goes to the agent the way Claude Code does when an agent is picked in
its list. Claude Code 2.1.332 has this: Enter on an agent's row in the list shows that agent, its
input's placeholder then reads "Message @<name>…" (cut to 20 columns) and what is typed there goes
to it; Enter on `main` returns to the main session; Esc while an agent is shown may stop it, so
Chat never sends one there. The keys, each only once newer output shows what the one before led
to: at an empty input whose hint row offers "↓ to manage", ↓ (the list takes the keys, highlight
on main), ↓ one row at a time to the agent's row, which must read running and be the transcript's
one agent with that type and description ("enter to view · x to stop"), Enter (the input's dim
placeholder names the agent's type; the list keeps the keys, its highlight on that agent, now
marked `●` with `◯ main`), the message as a paste, Enter once that same agent's input shows it;
done when the input is empty again. The filled agent row still has to identify the intended
agent after the paste, when its placeholder is gone and the hint may say “esc to stop”.
While the agent runs, Claude Code holds the message ("· 1 queued" on its
row) and writes it into the agent's own transcript only when it hands it in at the agent's next
step, as a `queued_command` without `commandMode`, which the reader takes as a prompt there; it is
never in the main transcript. A second message while Claude Code still shows that agent goes
straight in. ‹ Back returns Claude Code to the main session the same way: ↓ (highlight on main,
"↑/↓ to select · enter to view"), or ↑ when a pick left the list holding the keys on the agent it
shows (↓ cannot reach main from there), Enter on main; main shows again with the list still holding
the keys on it, and one Esc, only with no agent shown and main highlighted, gives them to the
input. The hint row ends with the effort after a gap ("◐ medium · /effort"), also while the list
has the keys; the reader cuts it off. A message for the main session (any intent, Override
included) waits in the box while Claude Code shows an agent by any sign (its placeholder names
one, the list's `main` row is not the filled one, or Chat left it on one and Back has not brought
it back), and while the agent list has the keys (a highlighted row under the input, whatever the
hint row says), where Enter would go to the list. Stop writes no Esc then either: while an agent
shows, Esc may stop the agent, so the box says to go ‹ Back first; with the list holding the keys,
Esc would go to it. Stop agent is not offered while an agent shows, and its closing Esc goes only
with `main` the filled row and no placeholder. A message to an agent waits while another message,
command or pick is on its way, and goes straight in only when Chat picked that agent, the
placeholder names its type and the list's filled row is the row that is this agent (another agent
of the same type has the same placeholder); keys typed in the terminal make Chat forget the agent
it picked. An agent that ended, or that the list does not show running, gets nothing: the box
says so and keeps the text, as it does when the screen does not show the agent selected in time
(saying so when the list is left holding the keys), a prompt holds the keys, or keys typed in the
terminal interrupt. Shell commands and attachments go to the main session only. Recorded from Claude Code 2.1.332 by the `agent-message` compat script
(`agent_message_*`, run 20261128-122040; the Esc after Back and the message in the agent's
transcript after its end from run 20261128-132937), with the agent's transcript (`agentcopy`).
`agent-back-busy` (run 20261128-132937) recorded Back during a running main turn: ↑ from the
agent the pick left highlighted, Enter on main, and the Esc from the list, which left the turn
running.

**Rewind.** The conversation's right-click menu offers "Rewind to here…" over a prompt the user
typed, in a tab with Chat, never over a subagent's transcript (refused there with a word). It goes through the CLI's own rewind list and never edits the transcript.
The first Esc only at an idle, quiet, empty prompt with no turn, pending call or menu (the checks of
a direct slash command); it shows nothing, so the second follows 150 ms later only while the screen
still shows that same prompt. The list ("Rewind", "Restore the code and/or conversation to the point
before…", each prompt over a row naming its code changes, "(current)", "Enter to continue · Esc to
cancel", in lower case from Claude Code 2.1.341 on) must open on "(current)"; then one Up at a time, each only once the highlight moved one
entry up (or the list scrolled by one), until the highlighted row reads the chosen prompt: its first
line, whole, or cut with "…" (a prompt of several lines always is). A later prompt the same row could
read stops it before Enter. Enter must lead to the prompt's choices, under "Restore to the point
before you sent this message:" with the prompt quoted; the card shows that screen's rows and its
numbered choices (for example "Restore code and conversation", "Restore conversation", "Restore
code", "Summarize from here", "Summarize up to here", "Never mind"), the list 8 px under the rows
(picture `rewind-choices`, from the recorded screen), and chooses nothing by itself. A
click moves the highlight one row at a time and Enter goes on the choice only with the same choices
on screen; it is done when neither rewind screen shows and the input is back (Claude Code then puts
the prompt back on its input after a conversation restore). Cancel writes Esc (back to the list),
then Esc (back to the prompt). Each step has a two second deadline (eight for the last Enter); any
mismatch stops, says why in the card (Open terminal, Close) and opens the drawer. A rewind that
stops with its list on screen closes it with one Esc, checked on the next screen, and says so (not
after Cancel, whose own Esc may still be on its way); when
its choices are on screen or no key can go, the card says the rewind screen is still open, keeps its
place over the panel card while that screen shows, and goes once it is gone. The rewind writes
nothing to the transcript, so the Chat view still shows the turns after the chosen prompt until
the next turn is recorded; that turn names an earlier message as its parent, and from then on
the reader shows the active branch only (`transcript/active.rs`): the chain from the newest record
back through `parentUuid` (through a compaction boundary by its `logicalParentUuid`). A record is
left out only when its own parents reach the chain through a typed prompt written before the
chain's next record there. A newer typed prompt is enough. A visible idle delivery
(`turnOrigin: "peer"` or `"task_notification"` and a notice to show) can replace the older prompt
only if that prompt has a linked child in the loaded records. An answer, progress or another
linked record counts as a child; without one, a delivery leaves the older prompt visible. This
also applies at the start when the chain is whole. A delivery and its reply are not themselves
replaced as siblings. A recap or notice parented to the previous turn and written after a new
prompt becomes the newest record without hiding that prompt. Records whose parents lead out of
the loaded slice stay until history pages in,
and records without a `uuid`, sidechains, a subagent's transcript, and records hanging off the chain
that do not start with a prompt (tool results recorded against their call, progress, notices) are
never left out. The Details pages follow the same branch, with two exceptions for what a rewind
does not undo. Tasks: Claude Code keeps the tasks a replaced turn made (recorded with 2.1.332 by
`recorder compat`'s `rewind-task`: a TaskCreate in the rewound turn is still in Claude Code's own
task files right after the rewind and after the next prompt), so the Tasks page keeps native tasks
(TaskCreate, TaskUpdate) from every branch, each marked "from a rewound turn" while its current
state was set in a replaced turn; a later change on the active branch makes it the branch's again.
Such a task left in progress does not count as running, also while its Claude Code still runs
(decided 2026-12-04): the work that set it is off the branch, so it is neither highlighted nor in the
Tasks count until a change on the active branch takes it up again.
A TodoWrite plan is treated the same way (the plan in force, marked when it came from a replaced
turn): the recording made no todo list, so whether Claude Code's goes back is not known. The
changed files are the shown items' writes and edits, and also those of replaced turns, marked "from a
rewound turn" with no row to go to: "Restore conversation" leaves the code as it is, and neither the
transcript nor the file history says which choice a rewind took (Claude Code appends nothing to the
transcript on a rewind), so such a change may still be on disk. A replaced write outside the session
folder can be opened from the list but is not granted to the conversation's links. An agent, background
shell or MCP task started in a replaced turn is left out once it is known to have ended (a rewind
stops no process, so a running one stays, with Stop). Recorded from
Claude Code 2.1.332 (`rewind_*`).

A Shift+Tab or Ctrl+B in flight is chat work like a send: the composer waits for it, a card click
says so instead of writing, and it ends (or fails) in a hidden tab too. A menu that stays open after
Enter (a toggle) is done as soon as newer output shows the chosen row changed; one that shows no
change at all by the deadline still stops with a notice.

Terminal input stops a card's key sequence in flight (an answer, a form, Ctrl+B, Stop agent, a rewind)
before its next key, as do Cancel and switching the tab to the terminal. Keys, pastes, mouse clicks
(with their drags and releases) and wheel notches sent as arrow keys count; a mouse move without a
button counts as no input at all, and a wheel report to a program that asked for the mouse leaves
card sequences going (each still checks the screen before its key) while still counting as input
for a send. Only an answer stopped before its Enter leaves its prompt to the terminal; an answer
whose Enter went ends quietly, a Ctrl+B or Stop agent leaves a notice that goes with its card, and a
rewind says so on its own card.

Every screen pattern lives in `view/chat/question/screens.rs` and `view/chat/submission/screen.rs`.
The fixtures next to them are recorded from the real CLI through a ConPTY (`*.txt`: rows and
cursor; `*.ansi`: also styles, size and the rows the terminal marks as wrapping; `plain_*`: started
without `TERM`). `cargo test probe_recordings -- --ignored --nocapture` with `CS_PROBE_DIR` set to a
folder of such recordings prints what the gates make of each. Recorded on 2026-11-27 for the
readiness rules: the idle input after a turn, at the start, with the next-prompt suggestion, with a
background shell, after Esc, after a declined prompt, under one- and two-row status lines, at 40 to
200 columns and 10 to 50 rows, after `/clear` and `/compact`; a running tool, agent and compaction
(the screen changes at least every 229 ms while a turn runs); typed, pasted (`[Pasted text #1 +13
lines]`), wrapped and queued input; questions, forms, permission prompts (the main session's, a
subagent's with the highlight on each kind of choice and after Esc, and the two prompts of two
calls made in one message), a call blocked by auto mode and the /permissions list of blocked calls
in each of its states, plan approval, the
rewind list and the panels of `/model`, `/effort`, `/config` (which takes two Esc to close),
`/status`, `/help`, `/mcp`, `/permissions`, `/resume` and `/theme`. A pasted picture's marker
was recorded by `recorder compat` (script `queued`): the text pasted after it follows without
a space. That script now waits for two different pictures' markers in order, then the caption;
the two-picture version still needs a live recording.

The fixtures prove the readers against the version they were recorded from; offline fixture checks
alone never raise the checked Claude Code version (`claude-code-ok.txt`), which needs a passing
live `cli-compat` run against the real CLI. For each new Claude
Code version `recorder compat` records these states again from the installed CLI and the readers
are asked what each screen is (`screens/compat.rs`, the expectations in
`tools/screen-recorder/expect`): by hand with `tools/cli-compat.ps1`, and daily in
`.github/workflows/cli-compat.yml`, which opens an issue naming the states that no longer read as
expected. `tools/screen-recorder/README.md` ("After a Claude Code update") says how to read a
failure and what to do. Its first run found that the second of two prompts was not recognised,
which the fixtures had not shown. It also checks what Chat reads from Claude Code's files and
flags: messages sent while a turn runs as the transcript records them, what Esc does with messages
waiting in Claude Code's queue and its own Send now for them, thinking shown as updates, and
branches cut at a turn's end resumed under their new ids in print mode and in the terminal
(scripts `queued`, `queued-text`, `queued-esc`, `queued-now` and `branch`), a new handover session
reading its file without a prompt and a command left typed on the input taken off with Ctrl+U
(script `handover`), and a handover-sized paste shown on the input in time (script `long-paste`).

**What still needs the terminal.** Each for a reason a key could not be justified: text the user
typed on the CLI's input (Chat will not delete it; the composer says so); a permission prompt Chat
cannot show whole (its top is above the terminal's screen, or a row does not fit the card), and a
decline with text for a prompt the pending call does not cover; changing a permission rule (the
/permissions tabs are read-only in Chat), and a blocked call whose row or command Chat cannot show
whole; a dialog with no footer Chat knows (after four silent seconds the terminal card shows it
and **Answer in terminal** opens the drawer); Claude Code's full-screen renderer or another full-screen program; a session
whose identity could not be verified; a card step whose screen did not follow within its deadline
(the card says which, and Open terminal).

**Renderer.** Claude tabs start with `TERM=xterm-256color` (a launch's own `TERM` stays). Windows
sets no `TERM` for a program started from the Start menu, and Claude Code 2.1.332 then takes the
terminal for one without Unicode: `>` for `❯`, `[ ]`/`[×]`/`√` for `☐`/`☒`/`✔`. With `TERM` set,
and nothing else, it draws as recorded. The readers take the plain drawing all the same (a tab
kept from an older version, a launch with another `TERM`): the input mark `>` counts only right
under the input box's rule, a ticked box is `[√]` or `[✔]`. 0.1.2 knew only `❯`, which is why the
installed app, unlike one started from a shell, refused every send.
Claude tabs start with `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` while Settings ›
Sessions › Classic terminal view is on (the default): Claude Code then draws on the main screen,
where the prompt checks above apply. The variable is set for that process only, never in Claude
Code's settings. The alternate-screen veto stays for every tab; in a tab started without the
variable it names the setting and `/tui default`. Recognizing the fullscreen renderer's own input box
needs a capture from a real session and is not attempted.

**A copied address pastes as the address** (owner, 2026-12-02). When the clipboard's plain text is
one address alone (`scheme://…` or `mailto:…`, spaces and a line end around it aside, nothing else
on the line), the rich text paste below is skipped and the text goes in as copied. Chrome copies
its address bar as a link titled with the page (`<a href="https://forge.example.test/">Forgejo: Beyond
coding. We forge.</a>` in the HTML, the bare address as the text), which the conversion made
`[Forgejo: Beyond coding. We forge.](https://forge.example.test/)`. The HTML is then not read at all
(`rich_paste::pasted`). A link inside more text, or a page's selection with a link in it, is still
converted.

**Rich text paste** (owner, 2026-12-01). A paste into the message box (Ctrl+V, the context menu's Paste,
Attach… → Paste) takes the clipboard's HTML (Windows "HTML Format", read from its fragment markers
or offsets) and pastes it as Markdown (`view/chat/rich_paste.rs`, the `htmd` crate): headings, lists
(`-` and `1.`), bold, italic, links, inline and block code (fenced, with the language when the
page names it), tables, quotes. It is used only when the clipboard also holds text (a copied picture
carries an `<img>` and no text, and still pastes as a picture) and the HTML has one of those tags:
a plain selection or an editor's copy (only `span` and `div`) pastes as the plain text, unescaped.
Pictures, scripts, styles and Word's conditional comments and `o:p` are left out, non-breaking
spaces become spaces, runs of blank lines collapse. A conversion that fails or leaves nothing pastes
the plain text. Files are unchanged. Review of 2026-12-01 (F12, F13):
htmd's backslashes are taken out of the text outside code (a path, `my_notes`, `$5` and `R&D` paste as
copied); Google Docs' `font-weight:normal` wrapper is not bold and a one-cell table is its text;
HTML over 1 MiB or nested over 200 deep is not converted; a paste that is only one code span or one
fenced line (`git status`, `/model opus`) pastes as the plain text; in shell mode, and when the draft
starts with `/` or `!`, the plain text is always used. **Ctrl+Shift+V** and the context menu's
**Paste as plain text** paste the clipboard's plain text as copied, unconverted, in any case (owner,
2026-12-02: "ctrl+shift+v occupied for plain text paste", as most apps and the terminal view do;
until then Ctrl+Shift+V pasted only a picture). They paste text only: with no text on the
clipboard nothing is attached and the box says that Ctrl+V or Attach… → Paste picture pastes a
picture. The context menu shows both keys beside Paste and Paste as plain text.

**Long pastes as cards** (owner, 2026-12-13, as ChatGPT does). A paste Claude Code would show as
its own marker (`[Pasted text #n +m lines]`: more than 800 UTF-16 units or more than two line
breaks, 2.1.346 measured; `view/chat/pasted.rs`) goes in at the caret, replacing any selected text,
as a compact "Pasted text" pill inside the box and as a card in the attachment strip. Card positions
are stored alongside the editor buffer and its undo snapshots. A display slot provides one caret step.
The paste keeps its original bytes, including CRLF, tabs, private-use characters and surrounding
blank lines. The card caches its first non-blank line, line count and label once on creation
and stores its text in an `Arc<str>`, so redraws, opening in the viewer and Copy never recount or
copy large pastes. **Show in text field ›** replaces the mark in place with the exact pasted text as
one undo step that Ctrl+Z reverses exactly (bringing the card back in place), and × removes the mark
as one undo step; Copy/Cut over a mark expands its text. Rich paste converts first, and the card
holds the converted Markdown. A paste into a command (`/`), a shell line (`!`), or the subagent
composer stays plain text (no cards there); a command refuses a draft that holds a card ("Show it in
the text field, or remove it"). A saved or queued-apart draft expands each card back into text at
its mark's position (a draft saves text and files only).
Sending: both terminal tabs and JSON tabs send the exact same draft, byte for byte, with each paste
where its mark stood and nothing trimmed. In a terminal tab each typed segment (with attached paths
before it) and each card goes as its own bracketed paste in order, in one write; Enter waits until
the input shows every segment in order, matching each card's marker separately (allowing a wrap at
any point inside `[Pasted text #n +m lines]`, rejecting wrong card counts and never matching short
typed text to a marker, while also accepting a paste shown verbatim). A JSON tab sends the same
composed text and names each card's exact text in `inline_pastes`.
When Switch sends a message with paste cards it pairs it with the prompt written to the transcript
(`crates/core/src/pastes.rs`, `sent-pastes.json` beside `config.json`, storing only session IDs,
prompt offsets and byte-range pairs). JSON sends pair by UUID, and terminal sends reserve prompt
offsets in send order (keeping plain sends in the queue so later identical cards cannot steal their
offset, discarding confirmed cancellations, and advancing past unrelated prompts so missed sends
retire without blocking later cards). The record holds up to 500 sessions and 200 prompts each,
within 8 MiB after merging under the file lock. A worker saves snapshots outside the UI lock and
retries pending writes after contention. Chat, the Session view and the Sessions details reader
decide sent-message cards strictly from that record, never by guessing from `<pasted_content>` tags:
a paste-only message shows as a card, the same paste renders identically with or without a caption,
typed multi-line messages stay plain text, and older messages with no record show as plain text as
before. Clicking a sent or draft card opens its shared `Arc<str>` in the viewer titled "Pasted text"
(numbering CR, LF and CRLF lines) with Copy, the bubble's Copy and right-click Copy message give the
full message (all keeping original line endings on Windows), and Find searches inside cards directly
without copying them. Up in the box brings a message with cards back as text; the text a rewind puts
back is Claude Code's own (not seen with cards yet).

**Motion** (`view/ui/motion.rs`). A new message, an appended part of the answer and a new card fade
in and rise a few pixels, following the newest output glides, and wheel notches glide on the window's
frame clock; the working mark pulses. All of it stops with reduced motion, in a window without the
focus or minimized, and in a hidden tab, and a settled chat keeps no timer for it.

**Local data.** File chips use the existing path quoting. Ctrl+V prefers clipboard text and pastes
the picture when the clipboard holds only a picture. Use **Attach… → Paste picture** (or the new
session's "Paste a picture") to choose the picture explicitly. Each paste keeps
its own picture data and thumbnail in memory, in paste order. Each attachment has its own remove
button, with paging for more than three at a time. A draft can hold up to 20 pasted pictures and
256 MiB of picture data, up to 96 MiB per picture. All tabs together have a 512 MiB draft-picture
budget, including snapshots still being prepared. The app reserves space before copying and gives
it back when the data is no longer held, or when compression makes it smaller.
Each picture stores only one format: PNG if available, then DIBV5, then DIB. A bounded worker makes
the thumbnail and packs compatible DIBs as PNG when smaller. A removable Loading chip occupies
the picture's spot meanwhile. Send waits for it; if preparation fails, remove or repaste that
picture before sending. The worker samples PNG rows for ordinary thumbnails without retaining a
full decoded image.
A picture send starts only from a visibly empty input. Switch backs up the current Windows
clipboard before replacing it (including classic and enhanced metafiles and palettes; up to 64
formats and 192 MiB, copied directly into owned Windows blocks under the clipboard lock).
If something cannot be backed up, no key goes until the user explicitly
chooses **Send anyway (some of your clipboard cannot be put back)**. This does not override the send
gate and never carries over to a queued or later send. Switch restores every format it could save,
including empty global-memory formats; if none could be saved, it clears its temporary image.
All of this about the clipboard is Windows. On Linux and macOS a picture is saved as a private PNG
file in the pictures folder ("Attachments and slash commands") and its path alone is pasted, which
Claude Code takes as `[Image #n]`; the clipboard is not touched, and the marker, caption and Enter
follow as below.
Another bounded worker prepares the first picture for the handoff, then prepares just the next
one while Claude Code reads the current picture. PNGs decode into the final Windows DIB block
with room left for its header from the start (up to 8192 pixels on either side and 96 MiB of
decoded pixels). The UI publishes those blocks without copying the decoded image again.
If a redraw or existing terminal text temporarily blocks the first Alt+V, the send returns to
the normal queue without holding the clipboard. The first prepared bitmap stays cached when
there is room in the process-wide budget; otherwise it is rebuilt when the input is ready.
The queue keeps the requested send gate and the prepared bitmap while another handoff or restore
holds the clipboard permit. A picture job that panics fails that job, not the worker lane. If a
lane exits, its buffered jobs wake the app with errors and the next request restarts the lane.
Switch stages the first picture on the clipboard and sends Alt+V alone. It gives Claude Code up
to twenty seconds per picture to show exactly one new `[Image #n]` after the markers already
confirmed, before setting the next picture and sending its Alt+V. **Ctrl+V in another app during
this handoff pastes Switch’s temporary picture.** Windows clipboard history and sync exclude it.
The clipboard owner and a private format identify it; Windows synthesizing a bitmap is not a new
copy. Switch puts the backup back unless another app copied something meanwhile, even after the
sending tab closes or the Sessions list is shown. The originating Chat says if restoration fails;
if the tab closed, the window shows a toast instead. A busy clipboard is retried for up to two
seconds from the first restore attempt; normal app shutdown waits within that limit and reports a
failure before exiting. Only after all markers
show does Chat paste any text, confirm its echo, and write one Enter. Timeout or an intervening input, permission,
clipboard or session change retains the draft. Failed picture or command staging blocks new sends until newer
terminal output shows a quiet, clean prompt. If paste succeeded but Enter did not, **Press Enter**
rechecks the staged input and retries only the Enter key. The composer keeps line breaks (the
bracketed paste carries them as CR, as a terminal pastes), replaces tabs with spaces, refuses other
control characters, and writes the text as bracketed paste followed by one app-generated Enter. A
message of several lines gets its Enter only once newer output shows it on the input line: the rows
from the `❯` row to the cursor equal the text (whitespace and wrapping aside), or the input is the
CLI's `[Pasted text #n +m lines]` marker (after all the pictures' markers when there are any), or,
for a draft with paste cards, each typed segment and each card's marker in order (allowing a wrap
anywhere inside a marker).
Five seconds without that keep the draft, press no Enter and ask to check the terminal. A slash command's line
may wrap onto more rows; one refused only because the prompt is not quiet yet waits up to three
seconds for it and then runs by itself. Ordinary
terminal paste refuses multiline clipboard text when bracketed paste is off. Composer Up on the
first displayed line and Down on the last walk real prompts in the main transcript, including
terminal input. Recall skips adjacent repeats, pages back through the transcript worker as needed,
and restores the original editor on Escape or Down past the newest. Editing or attempting to send
ends recall without restoring the old draft.
While the slash picker is open, it keeps the arrow keys. Expanded tool rows show bounded previews:
Edit compares the unmatched middle after common leading and trailing lines, Write shows
additions, and shell output uses only its first text lines. In Chat's Details panel, task rows
expand to show the full task text; agent cards show their details without expanding. The task list
comes from TodoWrite or the desktop plan tool, or from native TaskCreate/TaskUpdate calls whose results confirmed them
(the same reducer as the handover's; a failed call changes nothing); whichever changed last is
shown, and history paged in later is replayed in transcript order. **Changed files** lists successful
Edit/Write tool paths in the displayed conversation's loaded history, not a filesystem or Git diff.
The disclosure arrow expands a file's edits newest first, even if the file is unavailable. An edit
jumps to its exact tool row and expands its group and detail, pausing follow. Clicking the file name
separately opens the embedded Markdown viewer or asks the system for the default app for a supported
document or media type. It uses only an existing, verified transcript-named file and rechecks at
activation. When a turn is active, both conversation layouts show the CLI’s working line from
visible screen rows, not scrollback. A missing or unreadable timer falls back to time measured
since the app observed the turn. The spinner glyph is drawn centred in a slot as wide as the
widest glyph, the text after it starts at a fixed x, and each digit takes the widest digit's
width, so neither the animation nor a ticking counter moves the line. Stop uses the same
fresh-turn safety checks as the composer and
is inactive when those checks fail.

The composer's notice (this one, Cancel, Send now, Stop, Press Enter, Try again) is the toolkit's InfoBar with its actions in the same order and with the same controls; its text wraps and the layout takes the bar's measured height (`Chat::notice_h`, measured in `draw_chat_with` at the box's width), where it was a fixed 30 px strip.

**Shells** lists background commands and monitors. A `Bash` or `PowerShell` command appears
when its successful paired result identifies a background task. A command can request the
background ("Command running in background with ID: ..."), or Claude Code can move it there while it runs ("Command did not complete within its
120s timeout and was moved to the background (ID: ...)", "Command was moved to the background
(ID: ...) so that a message ...", "Command was manually backgrounded by user with ID: ...";
2.1.332). For a call that did not ask, the task ID must be the `backgroundTaskId` of the
record's structured result, and the notice is looked for by that ID after whatever the command
printed: a command that only prints such a line is no background shell. Later task notifications or matching successful status/stop tools determine the
finished state and exit code; a missing terminal record does not prove a shell stopped. The
visible expanded rows read at most the final 16 KiB through the reader worker and the fixed-volume,
no-reparse open, showing at most eight lines. Only a result's exact `<task-id>.output` under
Claude Code’s temp project (or that project’s current session) `tasks` directory is eligible.
Following is on by
default; pausing retains the displayed lines. **Full output** opens a literal UTF-8 snapshot from
the start (first 1 MiB). Shell logs are view-only: no external open action or active links. **Stop…**
binds confirmation to the tab, transcript generation and shell. Switch opens the terminal drawer
and can send a single Down key only at a verified, unblocked, empty CLI prompt with the adjacent
“↓ to manage” footer. Otherwise it explains the manual path; it never selects a menu entry or
stops a process.

**Monitors** share the shell rows and running badge in Chat and Session Details. Each row
shows “Monitor”, the description (falling back to the first 240 characters of the command), its
local start time and state. The assistant calls `Monitor` with a command, description and
optional `timeout_ms` or `persistent`. The successful user `tool_result` names the call in
`tool_use_id`. Claude Code records `toolUseResult: {taskId, timeoutMs, persistent}` and
“Monitor started (task ID, expires in …)”. Text-only copies also occur.

In the reported PR #210 session (Claude Code 2.1.334, 2026-12-03, UTC), task `bc518fvkd`
started at 08:53:49 with a 30-minute lifetime. At 09:23:49 its task notification contained
“[Monitor expired after 30m with no events delivered…” in `<event>` and omitted `<status>`.
The replacement macOS watch `b317w1ef2` started at 09:24:06. At 09:28:12 it delivered
`<status>completed</status>`, a summary ending in “stream ended”, and the event “ALL PASSED”.
Ordinary “Monitor event” notifications carry output and keep the watch open. Notifications
can be user records that start a turn, or `queued_command` attachments delivered during one.
Both identify the watch by `<task-id>`.

On a same-process `/clear`, `/resume` or in-place handover, the background journal carries
each open monitor’s task ID, label, start and expiry into the next session. Its reader matches
reports and successful stops to that ID, and Shells keeps the row through completion or expiry.
A new Claude Code process starts with an empty journal.

Other transcripts contain a successful `TaskStop` with matching `task_id` and
`task_type: "local_bash"`, including a copy with that JSON only in the result text. A later
session can also deliver `stopped` with “didn't finish before the previous session end”.
Switch stops counting a finite watch at its confirmed expiry even if delivery is missing.
An exited or replaced parent ends its watches. With an unverified parent, an open watch
shows “Not reported” and contributes only to the total.

**MCP tasks** have cards in Agents in both Session view and Chat. The chevron or detail line
expands a card. A workers call shows its worker, effort and job label when supplied. The reader
keeps only these display fields and the directory from the call's input. Only the `run` call
names them, and a session that follows a handover holds none: its task is carried from the
session left (in place or after `/clear`; the left transcript's `run` call comes with the carried
task) or known only from a later `result` call (a new tab). So every `run` call a pane reads is
also kept by session and job id in Switch's own `worker-calls.json` (the newest 500 entries, saved
under `lock_beside` and reloaded when the file changes or a job is missing; `bridge::calls`,
`worker_calls.rs`), which outlives the original that a handover sends to the Recycle Bin. A task
with no `run` call of its own takes the call kept for its session or its handover ancestors
(`marks.json`), never an unrelated session's saved call, else the label, worker and folder of the
bridge's own state file for it (which names no effort, so the worker's default effort shows). The expanded card shows
those fields, status, recorded start and end times, elapsed time and up to four lines of the
result. Full result opens the recorded output, Output opens a bridge job in Workers, and Show call
jumps to the original tool call. The expanded text is laid out on first expansion and cached with
the card for the model generation, revision, width, scale and palette.
MCP hit indices stay `agents.len() + i` regardless of display order. An MCP tool call that Claude Code moved to the
background is known only from what the transcript holds: the call's result naming the task
("MCP tool "server/tool" started server-side task JOB. It was moved to the background as task
ID"), a `<task-notification>` record when it ends (`taskKind: mcp-task`, its status, a summary and
the result) and a TaskStop result with `task_type: "mcp_task"`. A row shows the task id, status and
running time (from the call to the end record). The last step the server reports is kept by the
CLI in memory only, so it is said to be unavailable rather than guessed; Claude Code writes no
output file for these tasks. A task's name opens its result (at most 64 KiB, as the notification
held it) in the viewer, or jumps to its call while it runs; Switch does not stop MCP tasks (the
CLI's `/tasks` does). Nothing is fetched or asked of a tool.

**Workflow runs** (Ultracode) each have one card among the agents and MCP tasks. The arrow or
the rest of the card opens the run's details below it.
The Agents count includes them, and a workflow's agents are in its row and nowhere else (never
among the ordinary agents).
Everything comes from files Claude Code already writes
(`crates/core/src/transcript/workflow.rs`, checked against the 212 run folders in this account's projects folder, 2026-12-01):

- The `Workflow` call's inline script begins with `export const meta = { name, description, phases:
  [{ title, detail, model }] }`, a JavaScript literal. A strict small parser reads strings (single,
  double, plain template), numbers, true/false/null, arrays and objects with trailing commas and
  comments, and nothing else: an identifier, a call, a concatenation, a spread or `${}` gives no
  meta (all 169 recorded script heads read). Without an inline script the result's `scriptPath` file is
  read once; without meta the phases are the journal's own, in the order they first appear. The
  launch result gives `taskId`, `runId`, `workflowName`, `summary` (the description) and
  `transcriptDir`; the run folder is looked for next to the session first
  (`<session>/subagents/workflows/<runId>/`), the recorded path only if that is not there.
- `journal.jsonl` has four kinds of line: `launched`, `started` (key, agentId, label, phase), `result`
  and `failed` (key, agentId, which can be empty). It is followed from where it was last read, on every
  poll, and nothing else is read for a collapsed row. An agent is Running after `started`, Done after its
  `result`, Failed after `failed` (also one that failed before it started: it has no label and shows as
  "Agent that did not start"), and Stopped when the run has ended and it never reported. The sidecar
  never carries `finished`, so the end is only ever the journal's.
- The run's state is its notification or TaskStop (Completed, Failed, Stopped), Running while no end is
  recorded and the Claude Code that launched it is not known to be gone (the MCP task rule), and
  Unknown otherwise (also for a notification without an outcome): its running agents then show `?`.
  The row says the state, the time (from the launch, to the end or now), "3 running · 7 of 12 done ·
  1 failed", and the description in one line.
- **Resumed runs** keep their run id and their folder (51 of 51 on this machine): the journal goes on
  without a new `launched` line, and a key whose agent did not finish is `started` again with a new
  agent id (52 keys). The new Workflow call is a new task of the same run id, so the run is one row,
  owned by its newest launch (its time and end); the older launches are folded into it, and of a
  restarted key only the agent that started last is listed, in the place the key first had.
- Expanded, the card lists the phases (the meta's in order, then the journal's own; a phase with no
  agent yet says "not started") with their counts, and each agent under its phase with its mark, label,
  model and, for a running one, its last tool call. Only for an expanded row (and only for agents without a
  result) the agent's own `agent-<id>.jsonl` is read, from its last 256 KiB, for the last call and
  to tell **Waiting** (its answer is in while its own background work is open: the same rule as an
  ordinary agent's own file, `sidechain`); its `.meta.json` gives the model (`model`, else
  `pickedEffortModel`), else the phase's. A click on an agent opens its transcript in the
  subagent view (`Reader::open_subagent` finds it in the run folder; a transcript under
  `subagents/workflows/wf_*/` is an agent's, not a session's), with its label and state in the header.
  "Show call" jumps to the `Workflow` call. A failed or stopped run of the Claude Code running now also
  has "Resume in /workflows" in a terminal tab's Chat: it opens that panel with the keyboard in it, where
  `p` resumes the run (2.1.345).
- Targets name the run (`Hit::flow`, its launching result) and the agent (`Part::WfAgent`, a hash of
  its id), never a place in a list, so they survive runs starting and ending (F51); a press goes
  stale only with its run. MCP rows keep their indices.
- Not on disk, so not shown: `log()` lines, `phase()` calls of a phase that starts no agent, and how many
  agents are still to come; the row is sparser than the desktop app's, which reads the live run.
- **A native tab's own workflows** ([NATIVE-WORKFLOWS.md](NATIVE-WORKFLOWS.md)) are listed in its Agents
  tab with the same card and rows. `native_chat/flows.rs` turns the engine's state into a
  `WorkflowRun` with one phase for each step of the plan, and both kinds of tab draw it with the
  same functions of `view/chat/side/workflows.rs` (`paint_phase`, `paint_agent`, `paint_action`,
  `phase_note`, `agent_mark`, `agent_note`) and `Card::flow`. What differs: the state comes from the
  running engine and not from files, a step without a model shows where it stands in place of
  agent counts, and the card adds tokens and agents against the run's limits with **Pause**,
  **Resume** and **Stop**. While the run is under way the card's last line says what it is expected
  to take ("expects 4 to 6 agents, 40.0k tokens or more", in fewer words on a card too narrow for
  that), a lower bound the engine sizes without a model call; a run that is over has its id there.
  A run whose step is sized above its whole limit has no **Resume**, which would end the same way.
- **Launches long ago** (owner, 2026-12-02: a run launched 790 KB before the end of a 10 MB
  transcript vanished while it ran, once the tab was read afresh from its last 256 KB). When a tab's
  transcript is opened or read afresh after it was replaced, the history before that tail (at most
  its newest 64 MB) is streamed once on the reader's thread for background work alone
  (`Reader::scan_head`), after the tail itself is shown (`open_tail_first`, then
  `scan_head_pending`; the conversation does not wait for it): the calls, results, notices,
  stops and SendMessages that launch or end workflows, agents, shells, monitors and MCP tasks, parsed only
  for records that can hold them, with no conversation item made. So a run, or an ordinary agent's
  end notice, keeps its place however far back it was launched, and paging history in finds the
  same records again (each is kept by its place in the file). Measured on the reported 11 MB
  session: open in 230 to 290 ms instead of 165 ms, all four runs listed. A launch further back
  than 64 MB, or on a branch a rewind left, is not looked for (a run's folder alone gives no row).
  Work found that far back that an earlier Claude Code of the session started and never ended is
  not running: as for MCP tasks, workflow runs and agents, a background shell with no end counts
  as running only when it started after the Claude Code shown (`Model::shell_running`); otherwise
  it is listed with the finished ones as "Not reported", with no Follow or Stop, and is left out of
  the shell count, the Shells page's redraws and the goal's hold (review of f21d7a2).
  The heading over the rows that are not running reads "Finished", or "History" while any monitor
  shown as running in the transcript has a parent Claude Code not yet verified (it may still run,
  so "Finished" would be wrong for it). Carried monitors sort with the session's own rows:
  running first.

Every Details row opens its work from its name, the arrow still expanding it: a task jumps to the
newest plan update, an agent opens its sidechain transcript (not the one being shown), a shell
with a log opens its full output, a file opens as above and an output opens as below.

**Outputs** lists the newest occurrence of each HTTP(S) destination or verified saved path, with
tool-result pictures identified by their transcript references. It sorts by reported timestamps
when available. It reads assistant prose and bounded tool-result text for links, with no fetching;
opening requires a click and uses the default browser. Outputs and conversation links share the
same host checks and reject userinfo. Saved files use the same path authorization
as conversation links; a tool result mentioning an arbitrary filename does not grant access. The
shared viewer handles bounded Markdown, UTF-8 text and supported images. Cards are deduplicated per
turn and prefer the answer over a tool result that repeated the same link. Every chip and Outputs
row says what it is with an icon and a plain kind: PDF, document, spreadsheet, presentation,
Markdown, text file, audio, video, archive or file by extension; link, artifact or pull request
for web destinations, with the host or `owner/repo #N`, and the folder for a file. Sizes, page
counts and document previews are not read. The transcript reader knows no attachment blocks other
than pictures, so nothing else is shown as an attachment. Both Chat and Session
view share the Shells and Outputs Details rendering.

Context now uses
reported input and cache tokens; no limit or percentage is guessed. The toolkit’s TextField
is single-line; the composer wraps the app’s multiline editor at words, displays hyphens only in
overlong words, and has its own menu with Undo, Redo, Cut, Copy, Paste, Paste as plain text, Select
all and Set goal…
The composer has undo (Ctrl+Z) and redo (Ctrl+Y, Ctrl+Shift+Z) in `view/chat/undo.rs`, recorded
inside the composer's editor, so every way the draft changes is covered. Typing is one step per
word or after a one-second pause, a run of Backspace or Delete is one step, and a paste, a cut, a
completion, a recalled prompt (and leaving it) or a filled chip is a step of its own. A step brings
back the text with its caret and selection. At most 100 steps are kept; sending a message clears
them. Single-line fields (search box, dialog fields, Settings, the cards' answer fields) have the
toolkit's own undo and redo with the same keys (`fieldmouse::undoable`); the handover dialog's
multiline editor has none.
Caret keys follow a Windows text box. Shift extends the selection. Ctrl+Left and Ctrl+Right go to
the start of the previous or next word, where a run of punctuation is a word of its own and a line
break a stop. Ctrl+Backspace and Ctrl+Delete remove a word, one undo step each. Home and End go to
the wrapped line's ends; with Ctrl, to the draft's ends. Ctrl+A selects all. Up and Down recall
earlier prompts only without modifiers, so Shift+Up and Shift+Down always select. The word rules
live in the editor the composer shares with the handover dialog (`compact_dialog/editor.rs`); the
toolkit's `TextField` has its own word movement.
Shift+Enter at the end of a list line outside a fenced code block continues it at the same
indentation, incrementing a numbered marker (`1. `) up to three digits or repeating a `- ` or
`* ` bullet. On a marker-only line outside a fence it removes the marker without adding a line.
Elsewhere it inserts a normal newline. Enter still sends
a multiline numbered draft through the ordinary send gate.
**Effort for this session only** (owner, 2026-12-02). Claude Code 2.1.333 saves a typed
`/effort <level>` as the account's default for new sessions (`effortLevel` in the account's
`settings.json`), and Switch's settings sync then carries it to every account. Chat's effort choices
change the session only: the effort menu, and `/effort <level>` from Chat's box however it is sent
(Send, Send anyway, Send now, a held draft let go; the name in any case, the words split on any
whitespace, as Claude Code reads them), never paste the line. With attachments the line is refused
as Send refuses any command with them; in shell mode it is a shell line and goes as one; and an
`/effort` word the panel has no level for (`auto`, say), which Claude Code would save as the
account's default, is refused with that reason (`/effort` alone and `/effort ultracode [on|off]`
are Claude Code's own and go as typed; a JSON tab sends any of them as text, print mode applying
them for the session). When the prompt is free, the box empty (including attachments and shell
mode), and typing has rested for three seconds, a choice at the head of the queue opens the
panel at once. Otherwise a queued bubble names the level and offers Cancel. An older held draft,
a parked `/model`, a command whose input or reply is still being followed, and messages already
in Claude Code's running turn go first. Later messages, commands and effort choices wait in the
order submitted. A submitted draft waiting behind an effort keeps its text and attachments off
the editor so the user can start another. Picking from the menu does not submit the draft or its
attachments. The queue progresses in hidden tabs; sleeping waits for it.

Only at the head, with no draft, recent typing, turn or earlier work, does an unreadable prompt
use the effort's ten-second wait. On expiry the notice gives the gate's reason. While the panel
is being driven, its progress takes precedence over an earlier refusal, sending is locked, and
typing still edits the draft. Opening the panel does not close a picker or end history recall.
A refusal that belongs to another send keeps its retry; submitting the user's own effort line
clears its earlier refusal. A message sent with Send now or Send anyway while an effort was ahead
waits in the queue like any other; released, it goes through the ordinary send's checks for the
screen then, never the override judged on the screen it was sent from (review D3, 2026-12-03): a
turn that started meanwhile holds it until it ends, and a refusal asks again. Commands and further effort choices submitted from the list or box
while the panel is open join the queue. If the effort fails or the queue is interrupted (including
a switch to terminal layout), drafts and commands (picked from a menu or typed in the box) come
back unsent, each apart: never joined into one text, since a command joined to a draft would be
sent as one slash line (review D4, 2026-12-03). The first goes into the box at once if the box is
empty; the others wait as **Unsent draft** bubbles in queue order and come into the box one at a
time as it empties, each with its own attachments and shell mode. The box's own draft is left as
it was; when history is open, the draft from before Up is the box's (the previewed prompt stays
in history). Effort choices are not kept: the notice says the queue did not go. Restored text
does not keep the tab awake: it is saved with the tab and carried over its sleep (see the saved
draft under Chat over the terminal), except a picture from the clipboard, which lives in memory
only and keeps the tab awake as one in the box does.
Once `/effort` is echoed and
entered, the step reads where the panel's marker is (`screens::effort_panel`: the five levels on
one row, `▲` on the slider above), moves it one Left or Right at a time (encoded for the
terminal's modes), each once the screen shows the last, presses `s` ("s to use this session only")
at the level, and waits for "Set effort level to <level> (this session only)" (or "Kept effort
level as …"), which the chip then shows. A panel that does not open
(8 s), a marker that does not move (3 s a press, at most 8), a footer without `s` (Ultracode
toggled in the panel: Enter would then apply, never pressed) or no reply (3 s) ends it with Esc,
nothing applied, and the box says why. A screen Chat cannot read as the panel is closed with Esc
only when it shows the panel's full frame — a visible full-width rule directly above "Effort" and
a footer at the bottom of the screen from "←/→ to adjust" to "Esc to cancel", with no input box or
permission prompt ("Chat could not read Claude Code's effort panel,
so it was closed"); otherwise nothing is pressed and the box says so ("… If it is open in the
terminal, press Esc there"). An Esc the screen refuses is said as such ("Chat could not close
Claude Code's effort panel. Press Esc in the terminal"). When the window takes no writes, the Esc waits for it rather than
leave the panel open. A mouse-wheel report reaching the terminal mid-step does the same: the step closes the panel with that checked Esc (and says so) instead of being dropped with the panel open, unless `s` already went. Enter in the panel is never pressed: it saves the default. `effort-session` records
the steps for each new Claude Code version. A JSON tab sends `/effort <level>` as text: print mode
answers it "(this session only)" (recorded), and the chip reads the applied level from
`get_settings`.

The composer toolbar separates session values, actions and panels by their surfaces. Fixed-width
value controls keep their neighbours still as values change; effort is a five-dot scale and
context remains a token count, not a filled bar, because the transcript supplies no verified limit.

**Ultracode** (owner, 2026-12-02: "it makes no sense to use the built-in switch" as a keyword). The
effort menu's last entry switches Claude Code's own session Ultracode ("dynamic workflows on every
task"), which covers every prompt and leaves the text alone; nothing is appended to a message (until
0.1.11 each Chat message ended with a line `ultracode`). The entry sends `/effort ultracode` or
`/effort ultracode off` through the send gate as any `/effort <level>` (verified, quiet, empty
prompt; the text is echoed before Enter), and the command expects Claude Code's reply: "Ultracode
on (this session only): …", "Ultracode off. …", or a refusal ("Ultracode needs dynamic workflows
turned on (see /config)", "Ultracode isn't available on <model>"), else it says "Claude Code did not
report an Ultracode change". The command form was chosen over the `/effort` panel's own keys (Tab
toggles, `s` applies for this session): it needs no keys in a panel, and the panel's Enter, before
Tab, saves the effort level as the account's default. Never `/effort <level>` for this either:
Claude Code 2.1.333 answers a typed level with "(saved as your default for new sessions)" and
writes `effortLevel` into the account's `settings.json` per model (seen while recording), which is
why Chat's level choices go through the panel's `s` ("Effort for this session only").
The entry's check mark and the chip show the session's real state, read back from the screen
(`question::screens::ultracode`, recorded with 2.1.333, fixtures `effort_ultracode_*`): the effort
indicator at the right end of a row under the input (`◐ medium · ultracode · /effort`, without the
word when off), which a notice (a usage warning) can take the place of; at a clean prompt, the
input's top rule, which carries the word (`──── ultracode ─`) in a session without a name and is
plain when it is off (a named session, as Switch names its sessions, shows its name there either
way, so there only the indicator tells); and the `⎿` reply after the command. Until one of them
has said it the state is unknown and shown off. The transcript records the replies too (a
`<local-command-stdout>`), but is not used: a resumed session starts without Ultracode while its
transcript's last reply still says on. While it is on, the effort chip's label and lit dots are
purple, as Claude Code draws the word: its theme's `effortUltra` (#af87ff dark, #8700ff light) as
`look::ultra`, raised to 4.5:1 on the chip's ground (a test checks both themes and the hover fill).

**Ultracode on handover (owner, 2026-12-03).** An in-place handover preserves the current
Ultracode setting so work can continue with the same workflows. Claude Code 2.1.333 keeps it
over `/clear` in both terminal and JSON tabs. Once Switch follows the new session and verifies
it can send its first message, it sends the handover directly. The only leading command record
the first-message check skips is Claude Code's local `/clear`. A handover into a new tab starts
a fresh process with Ultracode off.

`tools/screen-recorder/scripts/effort-ultracode.txt` records the panel and both commands for each
new Claude Code version; it never sends a level and never presses Enter in the panel.
JSON tabs (JSON-MODE.md, "Ultracode"): the entry sends the same text, and the state comes from
Claude Code's `get_settings` reply (`applied.ultracode`), asked when the process is accepted and
after every turn; the entry is enabled only while that reply says `ultracodeAvailable` (or while
it is on, to turn it off), as the protocol's schema asks of hosts, and says "not known yet" before
the first reply.
An unknown model name too long for the control is shown as Model rather than a cut-off name.
**Composer conveniences**, all local (`view/chat/popups.rs`). `@` at the caret opens a list of
the session folder's files and folders, read once per tab on a worker: breadth first, at most 8
deep and 5000 entries, without hidden folders, `node_modules`, `target` and other build folders,
and without following links or junctions. Choosing inserts `@path` (quoted when it holds a space).
Ctrl+R searches the prompts the transcript reader already holds, newest first, each once; it loads
no older history. The CLI's grey suggestion for the next prompt is read from the live, empty
prompt row (`screen::clean_prompt`) only as one unbroken faint run starting at the caret, and never
as the CLI's fixed hints (`Try "…"`, `<…>`, an ellipsis, "for shortcuts"). It shows as a chip in
the empty composer; the chip or Tab fills the draft. Nothing is sent: no Tab reaches the CLI.
The message box shows three lines when empty and grows with the draft's wrapped rows up to 40% of
the chat column, then scrolls. The terminal drawer is sized against the smallest box and a fixed
30 px for the notice, so typing, or a notice that comes, goes or wraps, never resizes the terminal
(a taller notice takes from the conversation); a window too short to keep 80 px of conversation gets the two-line box.
Demo shows the waiting state, and its composer writes only to the synthetic terminal screen.

## Text fields

Every single-line field (the session search, the name dialogs, the new-session folder, the quick
switcher and rename boxes, the handover's new session name) takes the mouse through the toolkit's
`textfield::Pointer`: a click places the caret, a drag or Shift+click selects, a double click takes
a word, a triple click everything, and a drag past either end scrolls the text. Each field records
its text rectangle as drawn (`FieldHit`) every frame; a press in the box's padding goes to the
nearest end. One drag is held at a time (`fieldmouse.rs`). A right click opens the toolkit's Undo,
Redo, Cut, Copy, Paste, Select all (`TextField::edit_menu`), drawn above a dialog; outside the
selection it first moves the caret. Settings text rows, the hex box of a colour row included, use the
toolkit's own mouse editing (`Form::pointer_press`/`pointer_motion`/`pointer_release`, edge scrolling
through `text_scroll_deadline`) and its menu built from the real selection (`Form::edit_menu`,
`apply_edit_action`); the app only holds the drag and draws the menu. The Menu key and Shift+F10
open the same menu at the row. Secret rows (the native agent's and search providers' keys) refuse
Cut, Copy, Undo and Redo but take Paste. An open dropdown or colour picker takes the pointer, so no
text row under it gets the I-beam or the menu (`pointer_cursor_at`). A field under the picture overlay
or the usage popup gets neither the menu nor the I-beam. The
I-beam shows only over a field that takes the mouse now, the composer, the handover editor and
terminal text.

## Session organization

Each row of the session list has its account's colour as a dot (owner, 2026-12-02; before, the
dot showed only while a session ran or was unseen): the account of its tab or of its running
record, else the account it last ran as, from the launch history (`history.json`, the verified
launches and owners, read again only when the file or the accounts change) and then the Desktop
index, either only while that account is still there. With none of these there is no dot. A running session has a ring in the same colour around its dot,
and its state line says Running or Waiting for you as before; Unseen is said in the state line
only.

Recent, Projects, Threads and (when at least one indexed session has a label) Topics are remembered in
`config.json`. The old Folders setting migrates to Projects → Group by: Folder. Projects resolves each
working folder once per refresh on the scan worker. It walks up to the first `.git` directory or file,
follows `gitdir:` and `commondir` using paths relative to the files that hold them, and uses the
main checkout's `HEAD` as the branch reference. It does not run Git. On Windows the starting path
must have an ordinary drive letter mapped directly to a `\Device\HarddiskVolumeN` device and
reported as `DRIVE_FIXED`. Git pointers must stay on that drive. Metadata and file reads use the
validated native volume path with `OBJ_DONT_REPARSE`; UNC, mapped drives, junctions, symbolic links
and other reparse points are not followed. A submodule with its own gitdir
and no commondir stays separate. Missing folders, malformed markers and common directories that do
not identify a checkout fall back to the original folder. Within a project the visible members are
newest first, and the header age uses the same draw-time clock and timestamp as the first row.
Groups containing pins are promoted in Projects, Threads and Topics without splitting
the groups. Recent and the Folder option still have a separate Pinned section.

New handovers retain the display-only `handoverFrom` and store the exact source UUID in
`parentSessionId` in `marks.json`. Open a copy preallocates a different UUID, persists its source
before launch and passes it with `--fork-session --session-id`; failed starts remove the parent mark.
An old handover with only a title is not evidence of lineage. The bounded transcript head accepts
optional `forkedFrom.sessionId` and `parentSessionId` UUIDs in the first 32 lines; these two names are
compatibility guesses, not fields documented by the previous reader or verified against live
transcripts. Conflicting transcript candidates, unknown parents and cycles do not create links. The documented
Desktop `priorCliSessionIds` describes Desktop's aliases and still follows the existing scan policy
of keeping the current transcript. `parentUuid` is not a session link. Threads show the newest
visible member, with earlier members collapsed; text search reveals all matches.

Recent’s optional Sittings view merges visible non-pinned activity intervals within 30 minutes in
the same project and local activity day. Unknown starts use the last activity as a point; unknown
end times are never merged. A range that crosses midnight is clipped to its last activity day. The
cluster occupies its newest member’s position, and its members stay in newest-first order.
The scrollable details pane shows visible thread members first, then up to five other sessions
from the same project with nonzero Jaccard overlap of case-folded, stop-word-filtered first/last
prompt words. Each full scan builds one immutable prompt index off the window thread. Scoring
runs on a cancellable selection-scoped worker against that snapshot, then current visibility
and thread membership are applied before showing results. Related sends nothing to a model.

Under Related the details end with the selected session's **Conversation**: the shared conversation
view (`view::ui::Ui` over `view::model::Model`, as Chat and the Session view draw it) in its
embedded form, with no heading, page tabs, Attach or shell button, and read-only: no message
buttons, Stop, Rewind, Branch or right-click menu. It reads the transcript through the same
incremental reader, so the newest records first and earlier ones only on **Load earlier**, and
follows appends on the window's one-second feed timer while the Sessions page shows it. The region
is as tall as the pane less its heading (at least 280 px) and scrolls on its own: the wheel over it
scrolls the conversation, and once that reaches an end, the details around it. A click in it takes
Ctrl+C, Ctrl+A and Escape. Changing the selection drops the reader (its worker ends with it). The
demo reads a made-up conversation written to a temporary folder of its own that goes with it.

**Include topics when suggesting names** is off by default in Settings → Sessions. If enabled,
the existing confirmed naming request adds existing short topic labels and asks for an optional
topic beside each title. Its transcript excerpts and request count are unchanged. Review keeps
title and topic editable before acceptance. **Set topic…** edits or clears a local label without
running a model. Topics have at most three words and 60 characters; blank means no topic. The demo contains synthetic
projects, a worktree, a four-session thread, adjacent activity, Related prompts and topics.

**Search by meaning** (Settings → Sessions, off by default) adds a model-written summary to
literal search. **Model** is Claude Haiku through the CLI on the workers' account (the same
isolated `-p` run as Suggest names: an empty private folder, no tools, MCP, settings, slash
commands or session persistence) or an OpenCode model, run like the handover's summarizer (an
empty temporary folder, no project or Claude Code config, its own one-step agent that may use no
tool, `--standalone --archived`, title “Claude Switch search”). **List models** fills the OpenCode
choices on a worker; the list is shared with the handover dialog. The palette's **Summarize
sessions for search by meaning…** confirms first, naming the model, the count and what is sent:
the payload of a name suggestion (numeric ids, the first and up to three recent prompts, 500
characters each) for visible, not hidden sessions with no summary or activity since it, newest
first, at most 100 a run in requests of 20, plus the subjects already in use among those
visible, not hidden sessions, so groups stay stable. Each answer line gives a summary of at most 200 characters, up to eight keywords and a
subject (a topic-shaped label); invalid, repeated and out-of-range ids are dropped. They are kept
in `meaning.json` beside `config.json` with an FNV-1a fingerprint of the exact payload: a session
whose prompts did not change is not sent again, and the file is written after every request, so a
cancelled or failed run keeps what was answered. A request whose answer gives nothing readable
(prose, a refusal, cut-off output) fails the run and marks none of its sessions. A session with no
readable prompt, or one the model left out while answering others, is kept as a marker
(fingerprint, activity and model, no summary): it is not sent or counted again until its prompts
change or, for a left-out one, another model is chosen (an earlier real summary of it stays), and markers are
never searched, asked over, counted as kept summaries or used for subjects. A missing or damaged file is an empty cache;
**Forget** removes it. While the setting is on, the list's search (without a field filter) also matches a session, after the literal matches, when
every meaningful word of the search (one may miss from three or more; stop words and simple
suffixes ignored) begins a word of its summary, keywords or subject, locally; Details shows the
summary as **About**; Topics appears once any summary has a subject and its **By meaning** button
groups by subject across projects (sessions without one under “Not summarized”). **Ask about past
sessions…** takes a question and confirms before sending it with the kept summaries, keywords and
subjects (no prompts, folders or dates) of up to 200 visible sessions; the model answers with at
most 1,200 characters and up to ten ids, which open from the answer. The answer is kept by
question (case and spacing ignored), model and the fingerprint of the summaries it went over, so
the same question again is answered from the file without a request. All requests and transcript
reads run on one worker job; the dialog's Cancel kills the child process. The demo answers
locally with synthetic text and sends nothing. Each run is confirmed instead of recording a
provider consent, so the handover's consents are neither used nor changed.

## Terminal cursor and backdrop

Settings → Terminal saves `appearance.cursorShape`, `appearance.cursorBlink`, and
`appearance.terminalOpacity` in `config.json`. Every tab uses the latest preferences when drawn,
including the Chat drawer. The default cursor is a steady Block; Bar and Underline are fallbacks
when the program has not chosen a DECSCUSR style. Blink is off by default. When enabled it still
respects an explicitly steady cursor, the system caret interval, focus, visibility and reduced motion.
It starts again, on, after each key and after output that moves the cursor (by absolute line, so
scrolling counts) or changes its look, its screen or the cell under it. Output that repaints
elsewhere and puts the cursor back, as Claude Code's elapsed-time counter does every second while it
works, leaves the rhythm alone.

Opacity defaults to 100% and steps down to 60% by 5%. It affects normal backgrounds and padding,
not text, explicit terminal backgrounds, or selected cells. The toolkit can raise opacity for text
contrast. On a translucent frame the grid requests grayscale glyph masks even for cells the
toolkit promotes to opaque. Edges use source-over on premultiplied BGRA, not a second blend
against black. On an opaque frame the font returns to the system's antialiasing. The pinned
toolkit still raises opacity per ink colour, so dim text can have darker cell backgrounds.
Without an active Mica or Acrylic backdrop (including high contrast or loss of window
focus), the setting is disabled and the surface draws opaque. The scrollback thumb has a solid
gutter and the end notice is drawn on solid rows. The Chat drawer header is solid.

The terminal uses the same opacity and glyph masks whether an overlay is open or not. Over a
translucent terminal, menus and dialogs use solid, square-edged cards without exterior shadows.
Widgets with built-in shadows (such as toasts and tips) draw on a solid backing clipped to the
card; entrance animations fade the finished card over the grid. Only modal dialogs dim the
window: fading a black fill over the saved pixels blends premultiplied colour **and** alpha,
including where marked chrome meets the grid. No separate compositor surface is needed.

`--demo --demo-terminal bar,80,mica` previews this with a synthetic Chat drawer; a debug build
can add `--shell cmd.exe` to preview it with an isolated command prompt instead.

## Tab identity and interaction checks

The running-session poll retries unattached live tabs even when PID records are unchanged.
An attached pane keeps its draft. When the live record of the tab's own process names a
different session (the CLI's `/clear`, compaction or `/resume`), the pane follows it: it reads that
transcript (any age, same encoded folder, recorded folder must match) or awaits it as for a new
chat, cancels anything queued or staged, and requires a prompt written after the change before an
ordinary Send. A followed session the CLI had not written yet is recorded as the old one's
continuation (`parentSessionId` in marks, as for handovers); an existing transcript is not. A change
Switch cannot explain (the new transcript records another folder, or the record moves before a
new chat's first message created its file) clears the current identity used by Open, local marks, and
background transcript notices without moving that draft to the other session. A missing
PID record retains the existing duplicate-resume guard, not permission to send or mark seen.
`/fork` in Claude Code 2.1.332 starts a background session (its own process and live record,
`kind: bg`, its transcript a copy of the conversation that names the tab's session in
`derived-from` with `via: background`) and, as recorded by `recorder compat`'s `fork` script, leaves
the terminal in its session: the live record keeps its id, the tab's transcript gets the command's
records and Claude Code's note about the fork (`isMeta`, no prompt), and the next turn goes on in
it. The background session's process is not the tab's, so it is never taken for the tab. In
transcripts from 2.1.325 and once from 2.1.332 (2026-11-27), the session moved right after a
`/fork` instead: the transcript the fork left ends with a `continued-in` record naming a new id,
whose transcript (the active chain copied, then the new turns) is written only with the next
message. The shown pane follows that record as it follows a new id in the live record (awaiting
the transcript, linked as the old one's continuation), unless the live record names a third
session, and from then on a live record still naming the session left stands for the one it went
on in.
Real Chat panes start with both Send paths blocked until verification. A verified tab missing from
the Sessions index requests a refresh when asked to open a handover and explains how to retry.

Direct terminal input samples only file length at the cached verified transcript path; it
does not rerun transcript discovery. An unchanged tray tooltip does not call Explorer again
on terminal wakes. Explorer restart and a close-to-tray request bypass that cached decision.
Session-view Reveal uses the same sanitized Explorer launcher as Sessions.

A permission dialog must have its question, choices, and cancel footer together near the
terminal input cursor. Either send keeps the draft when this pattern is recognized. The
pattern is an English CLI screen heuristic, not confirmation that no interaction is pending.
`--demo --demo-permission` displays a synthetic dialog with a draft.

Main-user picture blocks count as a new turn for Waiting and background notices, without
contributing naming text. Failed saves of local names, pins, or visibility restore the
previous marks; unsuccessful hides do not change selection or offer Undo.

## Account and usage recovery checks

Adding a secondary account claims its directory exclusively; a collision advances the slug suffix.
Before its first CLI sign-in, Switch seeds a missing MCP list and creates Main's projects directory
and the shared junction. An independent projects tree is never replaced or removed. An existing
transcript can be resumed or forked only when the chosen CLI can reach that same file. A new CLI
launch or sign-in refuses an independent tree rather than silently splitting transcript history.

The Workers bridge is synchronized from committed settings, including after reset. Switch serializes
its updates to the bridge file and preserves unrelated keys. If sync fails, use **Settings → Workers
→ Sync bridge account settings** to retry. An unrecognized active-session response gives an unknown
count. If a confirmed restart is in progress, normal exit waits for its completion, including the
stop/start fallback and verification.

Usage retries local settings-lock contention within the request deadline instead of applying network
backoff. The credential reader decodes only the selected token and expiry values; other values remain
borrows of the wiped input buffer. Expiry and the deadline are checked again under the final submission
permit. Windows check the committed usage preference before rendering or accepting results; opt-out
discards unsubmitted usage balloons without dropping waiting-tab alerts. Undelivered warning claims
are retried, and expired claims are pruned under the ledger lock. Hovering leaves keyboard input with
the current control or terminal. `--demo --demo-usage-hover` echoes terminal keys into a process-free
screen; F8 reopens the passive preview for testing without launching Claude.

A verified live CLI identity can establish the owner of a new or copied session. Missing evidence
means **Unknown**, not Main. Windows rejects a running record whose last write predates the live
process's creation. The writer resolves a redirected profile above the app directory but refuses
redirects at or below the app directory. Settings, marks and saved tabs have an 8 MiB read limit
(larger saved tabs go to a side file, up to 128 MiB: see "Chat over the terminal");
oversized settings must be moved aside manually rather than reset without an exact backup.
