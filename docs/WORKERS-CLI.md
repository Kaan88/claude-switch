# Updating Claude Code with Claude Workers

1. Switch and Workers share `crates/claude-cli`. Switch uses the input rule and
   queued prompt readers. Workers also uses the stricter composer check, paste
   framing and session turn reader. The bridge owns process lifetime and its MCP queue.
2. `cli-compat.yml` checks the newest **released** Switch code. It drives the
   installed Claude Code against a loopback fixture in temporary profiles. It
   checks a queued follow-up, steering during a Read, and resume in both modes.
   A failed probe is run once more. A probe mismatch withholds only the
   `workers:` line and opens a "Workers: no CLI reader pass" issue; Switch's own
   `ok:` line depends on Switch's checks alone, and the version is still marked
   as checked (rerun by hand after a fix). Manual branch runs never publish.
   `workers-probe.yml` runs the same probe on changes to the reader against one
   pinned Claude Code; raise its pin to a version this workflow has passed.
3. A full pass adds `workers: <Claude version> <reader SHA-256>` next to the
   normal `ok:` entries in the GitHub release's `claude-code-ok.txt`. The
   optional mirror serves those bytes. Old clients ignore the extra key.
   Withdrawal still wins. An older release without the crate gives no worker pass.
4. The Workers bridge pins the tested Switch git revision in `bridge/Cargo.toml`.
   `bridge/claude-cli-reader.txt` records the built reader ID; Workers tests
   compare it to the embedded marker. The ID hashes the crate manifest, build
   script and reader source using LF endings. Add any new reader modules to
   `build.rs`. The ID is a compatibility label, not executable authentication.
5. On a changed ID the publishing workflow proposes a pin and lockfile change
   against `Kaan88/claude-workers`: every `Cargo.toml` that pins
   `claude-cli-compat` inline, every `Cargo.lock` that holds it and every
   `claude-cli-reader.txt`, found by search; it fails when only some are found.
   A rerun reuses a branch an earlier attempt pushed. Set the Switch Actions secret
   `WORKERS_PR_TOKEN` to a fine-grained token scoped to the Workers repository
   with Contents and Pull requests write. Without it, update the pin and
   reader file manually. Review Workers CI, merge and release Workers separately.
   No workflow installs a bridge on a user's computer.
6. At the install recheck, Switch reads the standard Workers file. For
   `claudeMode: "cli"` it requires the exact published ID in every registered
   `mcpServers.workers.command` binary in the primary and configured accounts.
   Missing evidence, wrappers or an unknown bridge hold the update, and the
   notice says which. A missing Workers file, or one without `claudeMode`, means
   Print JSON mode; a mode Switch does not know holds the update. A file that
   cannot be read whole (Workers Desktop may be saving it) is read five times
   over about a second, then holds the update with the reason. The file name
   must be `workers-bridge.exe` (any case on Windows) or `workers-bridge`.
   The copy OpenCode runs (`bridge\opencode-v1\workers-bridge.exe`) links
   the same reader and is checked the same way where OpenCode's global config
   (`config.json`, `opencode.json` or `opencode.jsonc` in
   `$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`, and the file
   `OPENCODE_CONFIG` names) registers it:
   the `cliworkers` server under `mcp.servers` (or, older, under `mcp`), and
   any other server whose program is the bridge. The program is the first
   item of its `command`; anything else there is a wrapper and holds the
   update, and the notice names the bridge "registered for OpenCode". A
   server switched off (`enabled: false`, `disabled: true`) or no such entry
   is not checked; a config that cannot be read whole holds the update like
   the Workers file. OpenCode's copy alone stands for the Claude side only
   when the primary account's `.claude.json` was read and names no bridge;
   a missing one holds the update. The native agent's MCP list (Settings ›
   Native agent) is checked the same way: a server named `cliworkers`, or
   whose program is the bridge, switched on; the notice names the bridge
   "registered for Switch's native agent". Choose Print JSON explicitly to stop using this gate.
   Not checked: the gateway, which also links the reader; standalone CLI
   updates, OpenCode project configs, `OPENCODE_CONFIG_DIR`,
   `OPENCODE_CONFIG_CONTENT` and other custom configuration paths,
   already running processes and external installers are outside Switch's
   control.

## Rollout and retest

The first published pass was for Claude Code 2.1.353 (on release 0.1.29). For a
change to the reader, merge and release Switch first. Run **Claude Code compatibility** manually on
main, leaving `ref` and `only` blank (a previous marker may exist). Verify
the release asset contains both entries for the installed version. Then
release the matching bridge and enable CLI mode. For later fixes, use a
manual `ref` run to test the fix before releasing Switch, then publish as above.
The gate checks the proposed update, not a retroactive downgrade of an
already installed version.
