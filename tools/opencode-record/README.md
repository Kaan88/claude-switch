# OpenCode HTTP/SSE Contract Recorder (`tools/opencode-record`)

Records real OpenCode server HTTP responses and SSE event frames across 12 scenarios using an
isolated `opencode serve --hostname 127.0.0.1 --port 0` child process and an in-process scripted
OpenAI-compatible stub (`stub_llm.py`, Python standard library only, no real model provider or
credentials).

## After an OpenCode update

From the workspace, with PowerShell 7, Python 3.11+, Git and the usual Switch build tools:

```powershell
pwsh -NoProfile -File tools/opencode-compat.ps1
pwsh -NoProfile -File tools/opencode-compat.ps1 -Version installed
pwsh -NoProfile -File tools/opencode-compat.ps1 -Version 2.5.1 -Only 'live,01,03' -Keep
```

The default is `latest`. For `installed`, only `--version` runs on the executable on PATH,
with a private profile. All three choices use the official GitHub release archive. Each run
verifies the archive against the release asset's SHA-256, including on cache hits, and stops
if the digest is missing or wrong. Nothing is installed. The cache is
`%LOCALAPPDATA%/claude-switch-opencode-compat` on Windows and
`~/.cache/claude-switch-opencode-compat` on Linux.

The full check runs `live.py` (including the offscreen tests, skipping the optional plugin),
then `record.py` and its leak check. Switch's session tests replay each new file through Chat
and check the snapshots and scenario assertions. Scenario 03 produces two files.
The cache retains the three most recently used release versions and five newest completed
runs under `runs/`. Each run writes a short `report.md` at the path printed at startup.
Scratch files are removed on exit. Pass `-Keep` to retain leak-checked recordings beside
the report under `recordings-<run>/<version>/`. A custom `-Out <directory>` saves both the
report and leak-checked recordings there, outside automatic retention. The checked-in
recordings stay untouched. A failure exits nonzero.
To investigate, rerun the same version with `-Only` and a comma-separated selection of
`live` (the live suite), `fixtures` (all recordings) or recorder numbers `01` through `12`.
Compare the failing recording with the checked-in version and the assertions in
`bins/claude-switch/src/opencode_chat/session/tests.rs`.

**OpenCode compatibility** checks the latest release daily on Windows and Linux against
the workflow commit. The local stub needs no provider credentials or paid requests.
Both jobs put their reports in the run summary. A full failure opens one issue per OpenCode
version. Incomplete checks retry daily. Each failure kind is reported once per version
across both platforms. A closed issue stays closed and gets at most one further comment.
A completed full check on main
is cached after both platforms finish and any failure is reported. A manual run bypasses
that cache. Set `ref` to check a different Switch branch, tag or commit without marking
the version, or `only` to select scenarios without marking it or opening an issue.
The workflow publishes no pass list and changes no release.

## Run all 12 scenarios against one binary

```powershell
python tools/opencode-record/record.py `
  --binary "C:\path\to\opencode.exe" `
  --label 2.5.1
```

Fixtures are written to `crates/opencode/tests/fixtures/<label>/<scenario>.jsonl` and checked
automatically after recording.

To run only specific scenarios (for debugging):

```powershell
python tools/opencode-record/record.py --binary "C:\path\to\opencode.exe" --label 2.5.1 --only 01,03,11
```

## Verify fixtures contain no leaks

```powershell
python tools/opencode-record/sanitize.py --check crates/opencode/tests/fixtures
```

Checks every `.jsonl` file for valid JSON, size <= 200 KiB, and absence of absolute user paths,
OS usernames, passwords, auth headers, and API keys.

## Native chat live tests

Run `python tools/opencode-record/live.py --binary "<path to the binary>"` from the workspace.
To run only the project session listing and reopen scenario, add
`--filter opencode_chat::live_tests::live_17`. It creates a conversation with the local stub,
lists it from a blank chat, and checks that attaching the returned ID in another chat loads the
saved transcript while the blank chat remains empty.

To load a real Magic Context plugin in the private main server and check the sidebar and detail
RPC responses through Switch, pass `@cortexkit/opencode-magic-context@0.49.143`. This is the
only approved package and version. Paths, mutable tags and other packages are rejected.
An omitted or missing executable skips the run. If the plugin option is absent or installation
doesn't finish in the private cache within 30 seconds, the runner prints a skip for `live_20`.
Other selected tests still run. A broken RPC on an installed plugin fails the test.

```powershell
py tools/opencode-record/live.py --binary "C:\path\to\opencode.exe" `
  --magic-context-plugin "@cortexkit/opencode-magic-context@0.49.143" `
  --filter opencode_chat::live_tests::live_20
```

The plugin's `MAGIC_CONTEXT_STORAGE_DIR`, XDG config/data/cache roots, project, and OpenCode DB
are all inside that private server's temporary root. The test never reads the owner's plugin data.

### Offscreen UI and TUI

Run once per executable, using a different output folder for each build. Omit the filter for the
whole suite. The following selection runs the plugin check and the three offscreen scenarios.

```powershell
py tools/opencode-record/live.py --binary "C:\path\to\opencode.exe" `
  --magic-context-plugin "@cortexkit/opencode-magic-context@0.49.143" `
  --filter opencode_chat::live_tests::live_2 --shots "$env:TEMP\switch-shots"
```

- `live_21` creates a session in a native pane and accepts the replacement dialog. Demo mode
  prevents discovery of the desktop CLI. The test replaces the inert terminal in that tab with
  Switch's PTY using the normal launch arguments plus `--server` for the verified private child.
  A second chat observes the PTY prompt. The picker reattaches the original tab and the test
  checks the transcript and draft before sending the draft and checking the same session again.
- `live_22` uses the main and tab menus, the folder dialog, filtered `/sessions` picker, existing
  tab focus, review dialog and terminal's **Open in Switch's chat** action.
- `live_23` injects the private listing because automatic discovery is disabled in test builds.
  Sessions and Ctrl+K must verify and open different session IDs through that registration.

## Isolation guarantees

- Servers run as `<binary> serve --hostname 127.0.0.1 --port 0`. The only interactive CLI launch
  uses an explicit private server URL in an offscreen PTY. No managed service is started.
- Creates a fresh temporary root with `XDG_STATE_HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`,
  `XDG_CACHE_HOME`, `OPENCODE_CONFIG_DIR`, `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
  `TEMP`, `TMP`, and an absolute `OPENCODE_DB` inside it.
- Inherits only an allow-list of operating system and executable lookup variables, sets a
  random `OPENCODE_PASSWORD`, and sets `OPENCODE_DISABLE_AUTOUPDATE=1`,
  `OPENCODE_DISABLE_MODELS_FETCH=1`, `OPENCODE_DISABLE_FREE_MODELS=1`,
  `OPENCODE_DISABLE_CLAUDE_CODE=1`, `OPENCODE_DISABLE_FILEWATCHER=1`, and
  `OPENCODE_DISABLE_PROJECT_CONFIG=1`.
- Before running any scenario, verifies that the listening URL is `127.0.0.1:<port>`,
  `GET /api/info` returns the spawned child PID and paths inside the temporary root, and
  `OPENCODE_DB` exists inside the temporary root; aborts and stops the child if any check fails.
- Rust checks the per-run token, root, loopback endpoint and PID against the runner's verified
  child metadata before use. It requires the private profile, caches, database, storage, temporary
  directories and disable flags, and checks them again before launching the TUI.
- Stops only the child processes it launched.
- The optional Magic Context plugin run installs into the isolated config and pins all plugin data
  to an isolated temporary storage directory.
