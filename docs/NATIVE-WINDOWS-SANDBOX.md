# Windows auto mode

Windows auto mode is **unavailable in this release**. The tab menu and Settings › Native agent
both say so. `WINDOWS_AUTO_MODE_APPROVED` stays `false` in `crates/agent/src/sandbox/windows.rs`.
Ordinary Switch returns before probing MXC or launching a test command, including at startup,
when opening or restoring tabs, when opening the tab menu, and in Settings. It creates no MXC
process, folder or registration. Even a direct launcher request returns 125. Normal prompts and
saved command rules still apply. The design and test plan below describe the experimental backend.

## Before it may be switched on

All code changes below are implemented and covered by non-MXC unit tests plus disposable VM test
groups, while live enforcement still awaits the disposable VM run, independent review, and owner
approval:

- Run every VM group in a disposable Windows 11 clone via `tools/vm-auto-mode.ps1` and inspect the
  plain result table (`smoke`, `files`, `protected_files`, `file_aliases`, `escape_vectors`,
  `limits_and_stop`, `inbound`, `network`, and `observe` for both crash and power loss).
- Confirm that single-folder container `AC\Temp`, private-folder `denied_paths`, nested/worktree
  read-only rules, whole-job limits, Stop handling, and per-container power-loss recovery all pass
  live in the clone.
- Review any row where Windows PSEC cannot enforce a boundary (such as hard links inside the
  writable project folder pointing to external files) before opening `WINDOWS_AUTO_MODE_APPROVED`.
- Keep new and restored Windows tabs off by default until the user opts in per tab.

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
  (sign in to Windows as the account running Switch and restart Switch if absent), and
- after rollout approval, a successful local offline launch check in a disposable tree using
  system `cmd.exe` with a 5-second timeout that verifies writes in the project and container
  `AC\Temp`, write denial outside and on `.git`, and read denial on a synthetic `denied_paths`
  fixture.

Missing capabilities, an invalid or conflicting project folder, or a failed launch stop the
command. There is **no fallback** to an ordinary shell or another backend.

The availability check never runs at startup and never blocks the window thread. When auto mode
is approved, the tab menu and Settings › Native agent show it as off by default (per tab, off
after restore) and run the one-time check on a worker thread only when the user first switches it
on (or explicitly triggers Check in Settings). Unavailable states show the exact plain-English
reason (not approved yet, Windows too old, missing deny-path support, not signed in, or check
failed). The result is cached for the life of the process.

## What a command can do

| Resource | Requested policy and limits |
|---|---|
| Project | Only the resolved tab folder is in `readwrite_paths`. A drive root, user profile, `AppData`, or any folder overlapping a private folder is refused. |
| Protected project files | Read-only at the project root and across nested repositories/packages: `.git` (including worktree `.git` pointer files and in-project `gitdir`/`commondir`), `.codex`, `.agents` (borrowed from OpenAI Codex `codex-rs/mxc-sandbox`, Apache-2.0), `.claude`, `.mcp.json`, `.opencode`, `opencode.json`, `opencode.jsonc`, `.vscode`, `.idea`, `.cargo`, `.husky`, `.githooks`, and `.envrc`. A linked worktree's external `gitdir` lies outside `readwrite_paths` and stays read-only. Windows `Write` and `Edit` tools ask before touching the same names in auto mode. |
| Temporary files | One writable temporary folder: Switch creates no `switch-mxc-*` directory and grants no extra temp path in `readwrite_paths`. Workloads use Windows PSEC's own per-container `Packages\sandbox.<GUID>\AC\Temp`. The launcher strips `TMPDIR` and keeps `TEMP`/`TMP` for PSEC redirection; `tools::bash::shell` aligns `TMP` and `TMPDIR` to `TEMP` when `TEMP` resolves to `*\Packages\sandbox.*\AC\Temp`, so `TEMP`, `TMP`, and `TMPDIR` all resolve to that single folder. The user's host `%TEMP%` gets no write grant. |
| Private folders | Denied via `FilesystemPolicy.denied_paths` (required by the probe): Switch's settings, sessions, keys and command output cache (`%APPDATA%\claude-switch`, `%LOCALAPPDATA%\claude-switch`, `%LOCALAPPDATA%\claude-switch-output`), `.ssh`, `.gnupg` (and `%APPDATA%\gnupg`), `.aws`, `.azure`, `.kube`, `.docker`, `gh`/`.git-credentials`/`.netrc`/`_netrc`, Claude (`.claude`, `.claude.json`, `.claude-accounts`, `%APPDATA%\Claude`), Codex (`.codex`), OpenCode, browser profiles (Chrome, Edge, Firefox, Brave), and Windows `Credentials`, `Vault`, `Protect`, `Crypto`, and `SystemCertificates`. Resolves Known Folders (`SHGetKnownFolderPath`), environment overrides (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GH_CONFIG_DIR`, `GNUPGHOME`, `DOCKER_CONFIG`, `AZURE_CONFIG_DIR`, `KUBECONFIG`, `AWS_*`, `OPENCODE_*`, `XDG_*`, `HOME`), and junction/symlink targets. Refuses conflicting project folders. Ordinary tool caches (`.cargo`, `.rustup`, `npm`, `pip`, `%LOCALAPPDATA%\Programs`, `.gitconfig`) stay readable so `cargo`, `npm`, `python`, and `git` builds keep working. |
| Other paths | Fixed local drive roots are read-only, subject to the user's permissions and `denied_paths`. Removable volumes, mapped network drives (`subst`), and UNC shares get no implicit write grants. |
| Links | Windows resolves directory junctions and symlinks against policy. Hard links have separate path entries: a writable in-project hard link pointing to an external file is a known path-based limitation of Windows PSEC; do not use auto mode in a tree with hard links to protected data. |
| Network | The tab switch controls outbound, inbound and host loopback access together. Offline requests deny all three. Online requests allow all three, including local services, subject to Windows support. There is no proxy exception. |
| Job limits | Switch's outer Windows Job Object sets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` (256 concurrent processes), and `JOB_OBJECT_LIMIT_JOB_MEMORY` (75% of physical RAM, floored at 2 GiB when RAM allows and capped at 16 GiB). These limits stack over MXC's nested `UiJobObject` across the launcher, contained shell and every descendant: generous for parallel `cargo`/`npm`/`python`/`git` builds while bounding fork bombs and runaway allocations. |
| Stop & background shells | Pressing **Stop** ends the foreground command and every descendant via `TerminateJobObject` on the outer job and waits up to 2 seconds for `ActiveProcesses == 0`. Background commands (`run_in_background: true` or commands moved to the background after their timeout) follow Switch's existing background-shell rule: Stop does not kill them, their completion notice waits for the user's next saved message, and they end when finished, killed via `KillShell`, or when the tab or app closes (`shells.end_all()`). |
| Refusals & approval | When a sandboxed command fails due to protected metadata (such as `git commit` on `.git`), network off, a write outside the project, a blocked private folder, or a launcher refusal, Bash appends a clear explanation telling the model not to retry unchanged and to call `Bash` with `outside_sandbox: true` and a reason in `description`. The user then sees a one-click approval card ("Runs outside the sandbox with network access.", Once / For this session / No; Always is not offered for leaving the Windows sandbox because saved rules cannot authorize leaving auto mode on Windows). |
| Desktop | PowerShell needs desktop and Win32k access (`ProcessContainerUiIsolation::Desktop`). Clipboard and input-injection restrictions remain enabled via MXC's `UiJobObject`. Registry read access (`registryRead`) is requested; persistent registry writes such as `HKCU\...\Run` are not granted. |

## Crash and power-loss recovery

Before waiting on any launched MXC container (including `verify_installation`), Switch queries the
child process's `TokenAppContainerSid`, resolves its `sandbox.<GUID>` moniker from the user's
Classes hive, confirms `DeriveAppContainerSidFromAppContainerName(moniker) == sid`, and flushes a
per-run JSON record (`File::sync_all`) to `%LOCALAPPDATA%\claude-switch\mxc-active\` (which is
itself inside `denied_paths`, so contained workloads cannot read or forge records). On normal
exit, Switch closes the MXC process handle first so PSEC tears down normally, then deletes the
record.

On recovery (before the installation check and before each container launch), Switch inspects only
its own recorded entries:

1. Rejects any record whose moniker does not start with `sandbox.`, contains unsafe characters, or
   does not derive the recorded AppContainer SID.
2. Verifies full inactivity: skips the record if the launcher PID+creation time is still alive,
   the child PID+creation time is still alive, or any running user process still carries that
   AppContainer SID.
3. Calls Windows' supported per-container `DeleteAppContainerProfile(moniker)`. If the AppContainer
   mapping had already vanished before power loss (leaving only the orphaned package directory),
   removes only that exact non-reparse `%LOCALAPPDATA%\Packages\<moniker>` directory.
4. Deletes the ledger record only once both the mapping and package directory are confirmed gone.
   Unrelated package directories, registrations, and temp folders are never enumerated or swept.

## Verification history and VM test suite

Earlier smoke and partial VM runs on Windows 11 build 26340.9882 (revision `f4fdccc0`) established
native PSEC launch, loaded-profile enforcement, basic network egress/ingress/loopback isolation,
and revealed the two-temp-folder issue, readable profile folders, and orphaned package directories
after power loss that this revision addresses.

### Running the VM suite in a disposable clone

Never run MXC tests on the owner's PC or against the original VMs under `E:\VMware`.

1. Compile the agent test binary on Windows without running it (keeps `WINDOWS_AUTO_MODE_APPROVED`
   `false`; the test binary uses `#[cfg(test)]` entry points gated on the VM sentinel):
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
   The script refuses any path under `E:\VMware` (including via symlinks or junctions), verifies
   the guest sentinel, copies the binary to `C:\cs-check\mxc-tests.exe`, runs every group, and
   prints one plain Markdown result table:

| Group | What it verifies (ordinary control vs offline & online MXC) |
|---|---|
| `smoke` | Local `verify_installation()`, shell controls (`cmd.exe`, PowerShell, Git/Python/Node/Cargo when installed), missing `LOCALAPPDATA` fail-closed, loopback, basic cancellation. |
| `files` | Single writable platform `AC\Temp` across `TEMP`, `TMP`, `TMPDIR` via `tools::bash::shell`; host `%TEMP%` unwritable; private-folder read denial across custom env vars and real test-account profile folders (Switch, `.ssh`, browsers, Windows Credentials/Vault/Protect); `USERPROFILE` conflict refusal. |
| `protected_files` | Top-level and nested `.git` hooks/config, worktree `.git` pointer file and external `gitdir`, `.claude`, `.mcp.json`, `.codex`, `.vscode/tasks.json`, `.cargo/config.toml`, `.husky`, `.envrc`. |
| `file_aliases` | Hard link to external file (reported honestly if Windows PSEC allows path-based mutation), directory junction, file symlink, 8.3 short name, `\\?\` extended-length path, NTFS alternate data streams, replacing protected `.mcp.json` and `.claude`, `subst` mapped drive, `\\127.0.0.1\C$` admin share. |
| `escape_vectors` | WMI `Win32_Process.Create`, `schtasks /Create`, COM `Shell.Application`, `sc.exe` SCM access, `HKCU\...\Run` write, host named pipe, host process termination, clipboard read & write, `FindWindow` + `PostMessage`, fake Credential Manager (`CredReadW`) fixture. |
| `limits_and_stop` | Default outer job limits stacked with MXC, tight `ActiveProcessLimit` enforcement inside MXC, Stop killing foreground MXC shell + child + grandchild with `ActiveProcesses == 0`. |
| `inbound` | Host connecting to container loopback TCP listener (denied offline, allowed online). |
| `network` | Public TCP 1.1.1.1:443, public DNS UDP 1.1.1.1:53, system DNS, local `http_proxy`, guest LAN TCP & UDP (requires `-VmIp` with NAT attached). |
| `observe` | `PHASE=crash` (kill owner process) and `PHASE=power` + hard power-off + `PHASE=after` (reboot, run `recover_abandoned()`, verify zero orphaned packages/mappings/scratch while preserving an unrelated sentinel package). |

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
