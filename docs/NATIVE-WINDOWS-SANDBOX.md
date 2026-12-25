# Windows auto mode

Windows auto mode is **unavailable in this release**. The tab menu, where it is the **Sandbox**
mode, and Settings › Native tabs › Permissions both say so. A tab saved in Sandbox mode opens in Ask mode. `WINDOWS_AUTO_MODE_APPROVED` stays `false` in `crates/agent/src/sandbox/windows.rs`.
Ordinary Switch returns before probing MXC or launching a test command, including at startup,
when opening or restoring tabs, when opening the tab menu, and in Settings. It creates no MXC
process, folder or registration. Even a direct launcher request returns 125. Normal prompts and
saved command rules still apply. The design and test plan below describe the experimental backend.

## Before it may be switched on

All product-side review fixes (sections A, B, and C) are implemented and covered by non-MXC unit
tests with injected sandbox overrides so ordinary local tests never start MXC even if the release
gate is opened. Live enforcement still awaits the disposable VM run, independent review, and
owner approval:

- Run every VM group in a disposable Windows 11 clone via `tools/vm-auto-mode.ps1` and inspect the
  plain result table (`smoke`, `files`, `protected_files`, `file_aliases`, `escape_vectors`,
  `window_messages` in the signed-in interactive user session, `limits_and_stop`, `inbound`,
  `builds` inside `<repo>\.claude\worktrees\<name>`, `git_main`, `git_worktree`, `git_extra`, `network`, `sites`, and `observe_crash` / `observe_power`).
- Confirm that single-folder container `AC\Temp`, pre-filter private-folder `denied_paths`,
  nested/worktree read-only rules (including `<repo>\.claude\worktrees\<name>`), hard-link
  creation denial, aggregate resource budgets, non-blocking Stop handling, and locked three-state
  per-container recovery all pass live in the clone.
- Keep new and restored Windows tabs off by default until the user opts in per tab, and turn
  network permission off whenever auto mode is turned off.

## Requirements

The native agent uses Microsoft's [MXC SDK](https://github.com/microsoft/mxc) 1.3.0 (pinned) and
only its Windows ProcessContainer backend. Switch creates no local accounts and installs no
service, firewall rule or filter. There is no setup step or elevation request. Windows creates
per-user container registrations and package directories during execution.

Microsoft lists Windows 11 builds 26100.9278, 26200.9278, 26300.9550 and 28000.2804 as the
first supported builds on their respective [servicing branches](https://github.com/microsoft/mxc/blob/main/docs/backends/process-container/os-version-support.md).
The runtime probe decides. A version number alone cannot confirm that the process security
environment (PSEC) is enabled. Switch requires:

- the native PSEC API (`base_container_api_present`),
- the `base-container` tier with no access-list changes (`needs_dacl_augmentation == Some(false)`),
- native denied-path support (`base_container_supports_deny_paths`),
- a [loaded Windows user profile](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regopenuserclassesroot)
  (sign in to Windows as the account running Switch and restart Switch if absent),
- startup recovery (run once per Switch process when auto mode starts; leftovers of an ended
  sandbox are logged at most as a warning and never switch auto mode off by themselves), and
- after rollout approval, a once-per-Switch-process local offline launch check in a disposable
  tree with spaces and non-ASCII names using system Windows PowerShell (`-EncodedCommand`,
  15-second timeout) that explicitly verifies every required observation: writes inside the project
  and container `AC\Temp`, write denial outside and on `.git`, refusal to create a hard link to an
  outside file, read denial on a synthetic `denied_paths` fixture, and canonical `TEMP`/`TMP`
  identity distinct from host `%TEMP%`. It distinguishes a slow-start timeout, restricted Windows
  PowerShell (AppLocker, WDAC, or ExecutionPolicy), and a real sandbox policy failure, offering a
  **Retry** action for transient/environment blocks while keeping permanent unsupported-OS and real
  policy failures final. The per-command launcher never re-runs this install check; it waits for
  parent confirmation on stdin before doing any capability probe or container work.

Missing capabilities, an invalid or conflicting project folder, incomplete protected-file
discovery, failed mandatory tracking, or a failed launch stop the command. There is **no fallback**
to an ordinary shell or another backend.

The availability check never runs at startup and never blocks the window thread. When auto mode
is approved, the tab menu and Settings › Native tabs › Permissions show it as off by default (per tab, off
after restore) and run the one-time check on a worker thread only when the user first switches it
on (or explicitly triggers Check in Settings), together with a local folder preflight check on the
tab's folder. Turning auto mode off resets network permission for that tab.

## What a command can do

| Resource | Requested policy and limits |
|---|---|
| Project & worktrees | The resolved tab folder is in `readwrite_paths`. A drive root, user profile, `AppData`, or any folder overlapping a private folder is refused. Switch's linked worktree layout `<repo>\.claude\worktrees\<name>` is explicitly allowed as the project root: only that worktree folder is writable, while the rest of `.claude`, sibling worktrees, the main checkout, and the real `.git` folder stay outside `readwrite_paths` (read-only). |
| Extra writable folders | Under **Settings › Native tabs › Permissions › Folders that commands may also write to in Sandbox** (empty by default), the user may add external or profile build-cache folders (such as Cargo, npm, or pip caches). Drive roots, protected folders, private folders, and parents of private folders are always refused in Settings, parent preparation, and the launcher. Settings and the card of a refused command offer the build caches found on the PC, one by one; Cargo's folder as a whole (`bin`, config, credentials) is refused, its `registry` and `git` are not. In an extra folder that is no build cache the same files are protected as in the project, under the same scan limits. |
| Protected project files | Read-only at the project root and across nested folders (no silent directory skipping, bounded at 50,000 ordinary entries plus 1,000,000 entries inside protected folders, depth 32, 512 nested protected entries): `.git` (including worktree `.git` pointer files and in-project `gitdir`/`commondir`), `.codex`, `.agents` (borrowed from OpenAI Codex `codex-rs/mxc-sandbox`, Apache-2.0), `.claude`, `.mcp.json`, `.opencode`, `opencode.json`, `opencode.jsonc`, `.vscode`, `.idea`, `.cargo`, `.husky`, `.githooks`, and `.envrc`; also the folder that the repository's `core.hooksPath` names (in its own, an included or the user's config, or that of the repository around the tab folder), the config files it includes, and the `.git` of each submodule in its index, checked out or not. Scans return an explicit completeness result and are cached with directory-mtime validation; an incomplete scan asks the user instead of running automatically and is rechecked before launch. Native `Write` and `Edit` share the same protected-path decision, revalidated at the actual write boundary under the edit lock. |
| Temporary files | One writable temporary folder: Switch creates no `switch-mxc-*` directory and grants no extra temp path in `readwrite_paths`. Workloads use Windows PSEC's own per-container `Packages\sandbox.<GUID>\AC\Temp`. The launcher strips `TMPDIR` and keeps `TEMP`/`TMP` for PSEC redirection; only sandboxed Windows PowerShell commands receive the `TMP`/`TMPDIR` alignment to `AC\Temp` (ordinary Windows commands are untouched). The user's host `%TEMP%` gets no write grant. |
| Listed private locations & environment | Resolved once in Switch **before** environment filtering and passed to the launcher as an explicit snapshot that the launcher may only preserve or tighten. All three mandatory Windows Known Folder categories (profile, Roaming AppData, Local AppData) must resolve; failed discovery or invalid custom env overrides refuse auto mode rather than treating paths as absent. Because Windows `CreateProcessSecurityEnvironment` rejects non-existent `denied_paths` entries (`0x80070003`), Switch filters candidates against on-disk existence **right before each launch**: a missing path is omitted only when its nearest existing ancestor is confirmed readable and examinable, whereas any access-denied, unreadable, unknown, or broken-reparse-point probe refuses launch. Conflict and extra-writable checks still apply to all candidate paths whether or not they exist yet. **Known short gap:** a private folder that does not exist when a command starts and is created *while that command is already running* is covered starting on the next launch. Denied via `FilesystemPolicy.denied_paths`: Switch's settings, sessions, keys, and both primary and fallback command-output storage (`capture::privacy_roots`), `.ssh`, `.gnupg` (and `%APPDATA%\gnupg`), `.aws`, `.azure`, `.kube`, `.docker`, `gh`/`.git-credentials`/`.netrc`/`_netrc`, Claude, Codex, OpenCode, browser profiles (Chrome, Edge, Firefox, Brave), and Windows `Credentials`, `Vault`, `Protect`, `Crypto`, and `SystemCertificates`, including junction/symlink targets. Secret-bearing environment variables are stripped by a **name-based predicate** (`is_secret_env_var`: provider prefixes such as `ANTHROPIC_*`, `CLAUDE_*`, `OPENAI_*`, `AWS_*`, `GITHUB_TOKEN`, `NPM_TOKEN`, exact names like `API_KEY`/`PASSWORD`/`TOKEN`, and suffixes/substrings like `*_API_KEY`, `*_SECRET`, `*_TOKEN`, `*_PAT`); arbitrary custom variable names that do not match those patterns are not automatically stripped. Inherited `GIT_CONFIG_COUNT` is validated before injecting scoped `safe.directory` entries. |
| Other local files | Fixed local drive roots are read-only outside the denied list: personal documents, other projects, and unlisted application state on local drives remain readable by sandboxed commands. Removable volumes, mapped network drives (`subst`), and UNC shares get no implicit write grants. |
| Hard links | Creating a new hard link to an outside file requires write-attribute access to the target and is blocked by Windows PSEC (and verified live by the install check and VM suite). **Known limit:** Windows ProcessContainer is path-based, so **existing** hard links inside the project folder or any extra writable folder pointing to files outside those writable folders retain independent path permissions and are not blocked (matching OpenAI Codex `mxc-sandbox`). Do not enable auto mode when the project folder or any extra writable folder contains pre-existing hard links to outside files; the tab menu and Settings toggle state this plainly when switching on. |
| Supported shells & Git Bash | Windows PowerShell (`powershell.exe`) and PowerShell 7 (`pwsh.exe`) run inside the sandbox. **Known limit:** **Git Bash (MSYS2 `bash.exe`) does not start inside Windows ProcessContainer** (its MSYS2 runtime fails DLL initialization with `STATUS_DLL_INIT_FAILED` / `0xC0000142` under the AppContainer token). Use Windows PowerShell or PowerShell 7 inside auto mode, or approve running Git Bash outside the sandbox when explicitly needed. |
| Network | With the tab's network switch on, outbound, inbound and host loopback access are all allowed, local services included. With it off a command reaches only the known sites, through a proxy of Switch's own: see [The site list](#the-site-list). A sandbox outside a tab's Sandbox mode has no site list and no network at all. Turning auto mode off resets network access to off. |
| Approval consistency & outside-sandbox rules | Every Bash authorization carries a `LiveRules` policy revision revalidated right before launch (after waiting for a concurrency slot and after preparation, across foreground, background, queued, batched, and subagent calls); if settings changed and the effective decision differs, fresh approval is required. Ordinary allow rules never authorize leaving the Windows sandbox. A separate **"Always run outside the sandbox"** rule for one non-shell, non-interpreter command prefix (such as `windows-ci` or `linux-ci`) can be created **only** by clicking Always on a refusal card, is shown and removable in Settings › Native tabs › Permissions, and is never offered for shells or interpreters. |
| Aggregate job limits | A **per-Switch-process** `SandboxBudget` limits concurrent sandboxed commands to 3 at once (excess foreground calls wait inside their deadline; excess background starts report that slots are full) and shares an aggregate memory envelope leaving at least `max(4 GiB, 25% RAM)` for the PC (capped at 16 GiB total, aligned to 1 MiB per slot) and 128 active processes per slot (384 aggregate). **Note:** these limits apply per Switch process, not machine-wide across multiple concurrent Switch instances. Limits stack over MXC's nested `UiJobObject`. |
| Preparation, Stop & shutdown | Blocking sandbox preparation runs off the shared Tokio runtime inside the command's single cancellable deadline. Process-tree termination is idempotent and separated into non-blocking `request_end()` (used by Stop, `KillShell`, tab close, MCP servers, and `Drop`, never blocking the window thread or destructors) and bounded one-time `drain_end()` + bounded pipe draining on the existing waiter thread, reporting any termination, job-accounting, or timeout failure explicitly. Background shells continue on Stop and hold their completion notice until the user's next message. |
| Refusals & headless | Preparation errors, trusted Windows launcher failures (via a parent-owned status file inside Switch's denied state dir), foreground exits, explicit background exits, and timeout hand-overs share one structured `SandboxRefusal` outcome with platform-accurate wording. Untrusted command output only adds a careful hint (naming the denied folder when visible) and never fabricates launcher refusals or recommends widening permissions. Duplicate outside-sandbox refusal cards are suppressed within a turn, and unattended headless runs emit a clear final refusal. |
| Desktop & services | PowerShell needs desktop and Win32k access (`ProcessContainerUiIsolation::Desktop`). Clipboard and input-injection restrictions remain enabled via MXC's `UiJobObject`, and window-message isolation is verified in the signed-in interactive user session (`window_messages` VM group). Registry read access (`registryRead`) is requested; persistent registry writes such as `HKCU\...\Run` are not granted. MXC 1.3.0's public `v1::ContainerRequest` / `ProcessContainerConfig` does not expose a `services` field (only the internal `dev` contract exposes `services.enumerate_visible` for PSEC 1.3); read-only service status queries (`sc.exe query`) are harmless, while AppContainer tokens drop Administrators privileges and SCM DACLs block creating, reconfiguring, starting, stopping, or deleting services. |

## The site list

Without full network access a command in Sandbox mode reaches package registries, Git hosts, toolchains
and distribution mirrors, and up to 64 exact hosts added under **Settings › Native tabs › Permissions**. A user entry grants no subdomains. The list, with the
source of each entry and what was left out, is in `crates/agent/src/sandbox/allowlist.rs`; the proxy is
`sandbox/proxy.rs`. macOS works the same way (Seatbelt then allows only the proxy's port on this
computer). **Linux has no site list**: its filters cannot let a command reach one address and no other,
so the network there stays on or off.

- Each command has its own proxy on a random port of 127.0.0.1, with a random password. It ends with the
  command, and its open connections with it.
- Windows is asked to deny all outbound traffic but to that proxy. MXC sets the proxy variables without
  the password, so the command's PowerShell sets `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` first.
- Only names are taken, on port 443 (TLS whose server name is the site asked for) and port 80 (plain HTTP
  whose `Host` is that site, one request per connection). A name is looked up once, and the connection goes
  to an address of that answer. If any of them is not public (loopback, private, link-local, cloud metadata,
  IPv4 inside IPv6) the site is refused, also one you added.
- When a command fails and the proxy had refused a site, the agent is told which one, and that
  `outside_sandbox` asks you.

Limits:

- The proxy does not read what is inside TLS. A command can send what it read to a listed site that takes
  uploads, such as a Git host or registry it has an account for, and to another site behind the same
  provider if that provider ignores the TLS name.
- Tools that ignore the proxy variables (Java, older .NET programs, plain sockets, SSH) have no network.
- Windows asks certificate issuers about revoked certificates past any proxy. Git and Cargo are told not
  to (`http.schannelCheckRevoke`, `CARGO_HTTP_CHECK_REVOKE`); certificates are still checked otherwise.
  `curl.exe` may need `--ssl-no-revoke`.
- Where the only way out is a company proxy, listed sites are not reached.
- MXC wants inbound traffic allowed beside a proxy. The VM group `sites` shows whether another program can
  then connect to a server that a command starts; it has not been run yet.

## Crash and power-loss recovery

Before waiting on any launched MXC container (including `verify_installation`), Switch queries the
child process's `TokenAppContainerSid`, resolves its `sandbox.<GUID>` moniker from the user's
Classes hive, confirms `DeriveAppContainerSidFromAppContainerName(moniker) == sid`, and flushes a
per-run JSON record (`File::sync_all`) to `%LOCALAPPDATA%\claude-switch\mxc-active\` (which is
itself inside `denied_paths`, so contained workloads cannot read or forge records). Tracking is
**mandatory**: if tracking cannot be established, Switch terminates the child immediately and
aborts the command. On normal exit, Switch closes the MXC process handle first so PSEC tears down
normally, and deletes the record only once the AppContainer mapping is confirmed `Absent`.

Recovery runs **once per Switch process** when auto mode starts (never on the per-command launch
path), serialized per user with a kernel-managed `LockFileEx` exclusive lock on `.recovery.lock`,
bounded to at most 16 records per pass, and restartable via atomic `.claiming.<pid>` renames:

1. Rejects any record whose moniker does not match the exact Windows PSEC form
   `sandbox.{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` (case-insensitive `sandbox.` prefix with a
   braced canonical UUID) or does not derive the recorded AppContainer SID (preserving invalid
   records for diagnosis).
2. Evaluates ownership and liveness through **one shared contract** (`assess_container`, used by
   normal completion, parent settlement after job cancellation/timeout, and startup recovery) with
   three explicit states (`Alive`, `Dead`, `Unknown`) across the launcher PID+creation time, child
   PID+creation time, and running user processes carrying that AppContainer SID (`WTSEnumerateProcessesW`).
   Any refused process inspection (`ERROR_ACCESS_DENIED` or any non-absent OS error) counts as
   `Unknown` and leaves the container and record untouched.
3. Works through one fixed worklist per startup recovery run, visiting each distinct record once
   (so stuck records at the front never starve recoverable records behind them) and safely
   reconciling leftover `.tmp` files. Only when ownership and all liveness checks are confirmed
   `Dead` does recovery call Windows' supported per-container `DeleteAppContainerProfile(moniker)`.
   Switch **never** recursively deletes package directories and performs no legacy scratch cleanup.
4. Deletes the ledger record only once **both** the AppContainer registry mapping and the
   `%LOCALAPPDATA%\Packages\sandbox.{GUID}` directory are confirmed `Absent`. If
   `DeleteAppContainerProfile` leaves the package folder behind, Switch keeps the record rather
   than deleting the folder itself. Leftover records from ended sandboxes log at most a warning
   line and never switch auto mode off by themselves.
   **Power-loss residue note:** After an abrupt power cut, an old AppContainer mapping or package
   directory from an interrupted container can stay behind without a surviving ledger record, and
   the exact cause of that persistence has not been conclusively established. Switch's startup
   recovery only deletes verified-dead containers that have a matching ledger record, so an old
   mapping without a surviving ledger record can stay indefinitely; unverified or non-Switch
   mappings are never touched.

## Verification history and VM test suite

Earlier smoke and partial VM runs on Windows 11 build 26340.9882 (revision `f4fdccc0`) established
native PSEC launch, loaded-profile enforcement, basic network egress/ingress/loopback isolation,
and revealed the two-temp-folder issue, readable profile folders, and orphaned package directories
after power loss that this backend addresses.

### Running the VM suite in a disposable clone

Never run MXC tests on the owner's PC or against the original VMs under `E:\VMware`.

1. Compile the agent test binary on Windows without running it (keeps `WINDOWS_AUTO_MODE_APPROVED`
   `false`; ordinary local tests use `sandbox::testing::SandboxOverride` and `#[cfg(test)]`
   guards so flipping the gate cannot start MXC on a developer PC):
   ```powershell
   windows-ci --wait test -p claude-switch-agent --lib --no-run
   ```
2. Run `tools/vm-auto-mode.ps1` against a **disposable VMware clone** outside `E:\VMware` whose
   guest has `C:\claude-switch-sandbox-test-machine.txt`:
   ```powershell
   .\tools\vm-auto-mode.ps1 `
       -VmPath "D:\vm-clones\win11-sandbox-clone\win11.vmx" `
       -TestBinary "<path-to-claude_switch_agent-test.exe>" `
       -GuestPassword $env:CS_VM_PASSWORD `
       [-VmIp "<guest-private-ipv4-when-NAT-attached>"]
   ```

## Diagnostics and builds

MXC diagnostic collection is switched off in this build. The workspace forces
`MXC_TELEMETRY_COMPONENT_PATH` to the empty string, and `crates/agent/src/sandbox/windows.rs`
asserts `!IS_UTC_ROUTED && !REQUIRED_COLLECTION_ELIGIBLE` at compile time and embeds the
`CS-MXC-BUILD-v1!` record inspected by `tools/check-mxc.ps1`. Recheck the SDK build script before
changing the `mxc-sdk = "=1.3.0"` pin.

The adapter follows OpenAI Codex's [MXC adapter](https://github.com/openai/codex/tree/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e/codex-rs/mxc-sandbox)
(Apache-2.0). Switch never logs the SDK's raw diagnostic buffer.

## The frozen PC

An earlier, separate prototype used local accounts and Windows Filtering Platform filters and
froze a development PC on its first command (`tcpip!InetAcquireWildcardPortUnderLock`). That
prototype was retired on a separate branch; no part of its setup or filtering code is used here.
