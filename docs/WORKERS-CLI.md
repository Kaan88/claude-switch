# Updating Claude Code with Claude Workers

1. Switch and Workers share `crates/claude-cli`. Switch uses the input rule and
   queued prompt readers. Workers also uses the stricter composer check, paste
   framing and session turn reader. The bridge owns process lifetime and its MCP queue.
2. `cli-compat.yml` checks the newest **released** Switch code. It drives the
   installed Claude Code against a loopback fixture in temporary profiles. It
   checks a queued follow-up, steering during a Read, and resume in both modes.
   A probe mismatch prevents publication. Manual branch runs never publish.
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
   against `Kaan88/claude-workers`. Set the Switch Actions secret
   `WORKERS_PR_TOKEN` to a fine-grained token scoped to the Workers repository
   with Contents and Pull requests write. Without it, update the pin and
   reader file manually. Review Workers CI, merge and release Workers separately.
   No workflow installs a bridge on a user's computer.
6. At the install recheck, Switch reads the standard Workers file. For
   `claudeMode: "cli"` it requires the exact published ID in every registered
   `mcpServers.workers.command` binary in the primary and configured accounts.
   Missing evidence, wrappers or an unknown bridge hold the update. Choose
   Print JSON explicitly to stop using this gate. Standalone CLI updates,
   custom configuration paths, already running processes and external
   installers are outside Switch's control.

## Rollout and retest

Merge and release Switch first. Run **Claude Code compatibility** manually on
main, leaving `ref` and `only` blank (a previous marker may exist). Verify
the release asset contains both entries for the installed version. Then
release the matching bridge and enable CLI mode. For later fixes, use a
manual `ref` run to test the fix before releasing Switch, then publish as above.
The gate checks the proposed update, not a retroactive downgrade of an
already installed version.
