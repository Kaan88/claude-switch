# OpenCode HTTP/SSE Contract Recorder (`tools/opencode-record`)

Records real OpenCode server HTTP responses and SSE event frames across 12 scenarios using an
isolated `opencode serve --hostname 127.0.0.1 --port 0` child process and an in-process scripted
OpenAI-compatible stub (`stub_llm.py`, Python standard library only, no real model provider or
credentials).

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
RPC responses through Switch, pass the plugin identifier from the owner config (the harness installs
it only under its isolated OpenCode config and storage roots):

```powershell
py tools/opencode-record/live.py --binary "C:\path\to\opencode.exe" `
  --magic-context-plugin "@cortexkit/opencode-magic-context@latest" `
  --filter opencode_chat::live_tests::live_20
```

The plugin's `MAGIC_CONTEXT_STORAGE_DIR`, XDG config/data/cache roots, project, and OpenCode DB
are all inside that private server's temporary root. The test never reads the owner's plugin data.

## Isolation guarantees

- Only runs `<binary> serve --hostname 127.0.0.1 --port 0` (never `--service` or any other
  subcommand).
- Creates a fresh temporary root with `XDG_STATE_HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`,
  `XDG_CACHE_HOME`, `OPENCODE_CONFIG_DIR`, `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
  `TEMP`, `TMP`, and an absolute `OPENCODE_DB` inside it.
- Removes all inherited `OPENCODE_*`, proxy, and provider API key environment variables, sets a
  random `OPENCODE_PASSWORD`, and sets `OPENCODE_DISABLE_AUTOUPDATE=1`,
  `OPENCODE_DISABLE_MODELS_FETCH=1`, `OPENCODE_DISABLE_FREE_MODELS=1`,
  `OPENCODE_DISABLE_CLAUDE_CODE=1`, `OPENCODE_DISABLE_FILEWATCHER=1`, and
  `OPENCODE_DISABLE_PROJECT_CONFIG=1`.
- Before running any scenario, verifies that the listening URL is `127.0.0.1:<port>`,
  `GET /api/info` returns the spawned child PID and paths inside the temporary root, and
  `OPENCODE_DB` exists inside the temporary root; aborts and stops the child if any check fails.
- Stops only the child processes it launched.
- The optional Magic Context plugin run installs into the isolated config and pins all plugin data
  to an isolated temporary storage directory.
