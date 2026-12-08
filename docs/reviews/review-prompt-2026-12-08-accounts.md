# Review prompt: whole-app review, area 1 — credentials and accounts

**Claude Switch** is a Rust desktop app (Windows, Linux, macOS) that runs several Claude Code accounts side by side. It starts the `claude` CLI for each account with its own `CLAUDE_CONFIG_DIR`, shows sessions and usage, ends worker process trees, pastes pictures and updates itself. Its UI comes from the in-house toolkit `Kaan88/markdown-shared-rs`.

**This is not a diff review.** It is the first of a series that reviews the whole app one area at a time. Review the code as it stands at branch `review/2026-12-08-accounts` (commit `34faddc5` plus this prompt as a file). The only change in this PR is the prompt itself.

**Area: everything that touches an account's login, its secrets, and the account list.** Ask of each item: can a secret leak, be written where it shouldn't be, be read for the wrong account, or be lost? Can an account's files be damaged or mixed up with another's?

## In scope, ranked by risk

### P0 — secrets
1. **Reading the login token for the usage request.**
   - [usage.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/usage.rs): `read_token`, `Token::bearer`, and the cache (`load_cache`, `save_cache`). It reads `.credentials.json`, or on macOS the Keychain.
   - [keychain.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/keychain.rs): the Keychain item's service name (the hash of `CLAUDE_CONFIG_DIR`), `has_login`, `read`, and the `security` exit codes.
   - The request: [usage_fetch.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/usage_fetch.rs), [unix.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/usage_fetch/unix.rs) (ureq and rustls), and `bins/claude-switch/src/usage_fetch/win/` (WinHTTP).
   - The scheduling and result state: [usage.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/usage.rs).

   *Questions:*
   - Can the token reach a log, an error message, a crash report, the usage cache, a toast, the clipboard or the screen?
   - Is it held longer than one request needs, or copied where it isn't wiped?
   - Can the request go anywhere but the fixed host? Think about proxy variables, redirects, DNS and the certificate roots.
   - Could the wrong account's token be sent, for example if the Keychain service name or the `CLAUDE_CONFIG_DIR` hash is computed for the wrong folder?
   - Is an expired or malformed credential handled without a retry storm?
2. **Signing in, and what a login leaves behind.**
   - [launch.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/launch.rs): the login launch, and the environment every CLI tab gets.
   - [accounts.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/accounts.rs): `has_saved_login`, `status`.
   - [cc_status.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/cc_status.rs): what Settings › Claude Code › Status reads.

   *Questions:*
   - Can one account's tab start with another account's `CLAUDE_CONFIG_DIR` or credentials?
   - Does any environment variable from Switch (or inherited from its parent) leak a secret into a child process that shouldn't have it?

### P0 — account files
3. **Adding, renaming and removing an account.**
   - [accounts.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/accounts.rs): `slug_for`, `check_name`, `add`, `add_sharing`, `rename`, `remove`.
   - The Accounts dialog: [dialogs.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/dialogs.rs) (`accounts`, `account_action`, `add_account`, `accounts_changed`) and `dialogs/accounts_tests.rs`.
   - The app's settings file: [config.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/config.rs).

   *Questions:*
   - Can a name or slug escape the accounts folder (`..`, separators, reserved Windows names, Unicode tricks)? Can two accounts end up with the same folder?
   - Does removing an account ever delete or orphan the login it held, or files another account still links to?
   - What happens when a tab of that account is still running?
4. **What a further account shares with the first.**
   - [share.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/share.rs): links in the CLI folder, the shared memory folder, and the MCP server list.
   - [settings_sync.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/settings_sync.rs) and `settings_sync/plan.rs`: Claude Code's settings kept the same in every account.
   - [cc_config.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/cc_config.rs) and [lock.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/cc_config/lock.rs): the careful write of `/config` entries under Claude Code's lock.

   *Questions:*
   - Can `.credentials.json` (or any other secret) ever be linked, copied or synced into another account?
   - Can a sync copy a file over newer changes, or win a race against a running Claude Code that is saving the same file?
   - Is the lock handling correct, given that a lock is never stolen by age?
   - Does following a link or junction ever write outside the account's folder?

### P1 — sessions crossing accounts
5. **A session moved to another account.** [account_copy.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/account_copy.rs): the copy takes the original's name and pin, and the original goes to the Recycle Bin once the copy is verified.

   *Question:* Can the original be binned when the copy isn't complete, or when the copy belongs to an unrelated session?
6. **Rollover across accounts.** [rollover.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/crates/core/src/rollover.rs) and [rollover_hook.rs](https://github.com/Kaan88/claude-switch/blob/review/2026-12-08-accounts/bins/claude-switch/src/rollover_hook.rs). The hooks are passed with `--settings` and are never written into an account.

   *Question:* Is anything written into an account's or the user's own settings after all?

## Known and accepted (don't report again)
- macOS Keychain exit codes have not been checked natively.
- The daily retry after a bundle-exchange refusal.
- No macOS test for `NO_EXCHANGE`.

## Review areas
- **Security:** secrets, injection, path traversal, TOCTOU, permissions of files Switch creates (they should be readable by the owner only where they hold anything sensitive).
- **Correctness:** data loss or mixing between accounts, races with a running Claude Code, and failures on each OS.
- **Implementation:** structure, simpler alternatives, duplicated logic between the three OSes.
- **UI design:** the Accounts dialog and the Status page. Say NONE if nothing.
- **Usability:** error messages for a missing or expired login, and adding the first and the second account.

## Skip
- Anything outside this area. Later PRs cover the rest.
- Formatting, naming, comment wording and style nits.

## Required deliverable
Write the full report as a **downloadable Markdown file named `review-report-2026-12-08-accounts.md`**, not in the chat reply. Use this table:

| # | Area | Severity | File:line / Screen | Issue | Impact | Fix |
|---|---|---|---|---|---|---|

Give a real `file:line` for every finding. Say **NONE** for an area with no findings. No style nits.

---
_Generated by [Claude Code](https://claude.ai/code)_

