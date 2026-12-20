# Windows auto mode

Windows auto mode is **unavailable in this release**. The tab menu says so.
`WINDOWS_AUTO_MODE_APPROVED` is false in `crates/agent/src/sandbox/windows.rs`. Ordinary
Switch returns before probing MXC or launching a test command, including at startup, when
opening or restoring tabs and in Settings. It creates no MXC process, folder or registration.
Even a direct launcher request returns 125. Normal prompts and saved command rules still apply.
The requirements and test results below describe the experimental backend.

## Before it may be switched on

- Prove that only one temporary folder is writable and that crash and power-loss recovery
  remove leftover scratch folders, packages and registrations.
- Verify every row under [Not verified](#not-verified), including file aliases and shares,
  protected replacements, system services, startup keys, Switch processes and pipes,
  desktop interactions and Credential Manager.
- Repeat the corrected UDP test live. Check outbound delivery, a separate LAN peer,
  inbound connections from another machine and the system proxy with networking off and on.
- Set and verify memory and process-count limits for the whole job.
- Document and test what Stop in the window does to foreground and background commands.
- Verify it in the real app: the launcher, background commands, subagents, the variables a
  command receives, and project files that a program outside the sandbox later runs.
- Deny reads of private folders, including Switch settings and sessions, SSH files and
  browser profiles. Verify those denials on the user's machine.
- Require all protection tests to pass in the VM, a clean independent review and owner
  approval. Keep new and restored Windows tabs off until the user opts in per tab.

## Requirements

The native agent uses Microsoft's [MXC SDK](https://github.com/microsoft/mxc) 1.3.0 and only
its Windows ProcessContainer backend. Switch creates no local accounts and installs no service,
firewall rule or filter. There is no setup step or elevation request. Windows creates per-user
container registrations and package directories during execution.

Microsoft lists Windows 11 builds 26100.9278, 26200.9278, 26300.9550 and 28000.2804 as the
first supported builds on their respective [servicing branches](https://github.com/microsoft/mxc/blob/main/docs/backends/process-container/os-version-support.md).
The runtime probe decides. A version number alone cannot confirm that the process security
environment (PSEC) is enabled. Switch requires the native API, the base-container tier, and
no access-list changes. Missing capabilities, an invalid request or a failed launch stop
the command. There is no retry in an ordinary shell or another backend.

The account must have a [loaded Windows profile](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regopenuserclassesroot).
Sign in to Windows as the account running Switch and restart Switch. After rollout approval,
Switch also requires a successful local offline launch with verified file access in a disposable
tree before offering the switch. The check uses the system cmd.exe with fixed inputs and a
five-second SDK timeout. The result is cached for that process. A new launcher checks again.
The local check covers launch and file access. Network policy is tested separately in the VM.

## What a command can do

| Resource | Requested policy and limits |
|---|---|
| Project | The resolved tab folder is writable. Switch grants read-only access to its top-level `.git` (including hooks and config), `.claude` and `.mcp.json`. Git commands that update the index or references may fail. A drive root cannot be the project. |
| Temporary files | Switch requests one fresh directory for TEMP, TMP and TMPDIR. The VM exposed two writable folders, Switch scratch and a separate package TEMP. The user's whole temporary directory gets no write grant. See the interruption tests below. |
| Other paths | Fixed local drive roots are read-only, subject to the user's existing permissions. This can include private files in the user profile. Removable volumes, mapped network drives and UNC shares get no implicit grants. Switch requires a local fixed drive for both project and temporary storage. |
| Links | Windows applies policy to resolved directory aliases. Hard links have separate path permissions. A writable name can change contents also visible through a read-only name. The boundary is on paths, so do not use auto mode in a tree with hard links to protected data. |
| Network | The tab switch controls outbound, inbound and host loopback access together. Offline requests deny all three. Online requests allow all three, including local services, subject to Windows support. There is no proxy exception. |
| Processes | Foreground and background shells share a launcher that requests a kill-on-close job. The VM tests observed one sleeping child after tree cancellation and a foreground workload after its owner died. They did not establish what happens to every descendant or to background commands when the user presses Stop. |
| Desktop | PowerShell needs desktop and Win32k access. The policy retains clipboard and input-injection restrictions. It requests registry read access. |

The permissions above describe the SDK request. A successful availability probe is no proof of
enforcement. The disposable-machine test compares ordinary and sandboxed commands and reports a
skip if the machine lacks the backend. It must be run separately from the normal workspace tests.

## Verification on Windows 11 build 26340.9882

The initial smoke tests ran in a disconnected VMware clone with the release gate closed.
Normal test runs skip the guest entry points. The SDK's capability probe passed even when the account
had no loaded user hive. Both the SDK sample adapted to Windows and Switch's policy failed
at `CreateProcessSecurityEnvironment` with HRESULT `0x80070002`. Windows AppModel-Runtime/Admin
events 37 and 21 recorded failure to register the sandbox SID in `CreateAppContainerProfile`.
That is internal to Windows' native PSEC call. Switch never selected an AppContainer backend.

Signing in to the test account loaded its user and Classes hives. The same service-session
invocation, OS and executable then returned `hello` and exit 0 for the sample, the Switch
policy, Windows-only read access, omitted metadata rules, default UI and default environment.
After reboot, the profile directory existed but the hives were absent again. The new profile
check refused until sign-in. No Windows features, access lists or job restrictions had to change.

| Test | Result |
|---|---|
| Missing API, non-native tier or unconfirmed ACL handling | Passed synthetic refusal tests. The hosted runner also reported no ProcessContainer. |
| User profile absent after reboot | Passed. The probe requested Windows sign-in. |
| Real launch check after sign-in | Passed. A fixed offline system cmd wrote in the project and scratch folders. Both the sibling and protected Git files kept their original contents. |
| Missing LOCALAPPDATA | Passed. Ordinary cmd wrote a marker. The launcher returned 125 and left no marker. |
| Shell controls | Passed. cmd.exe and Windows PowerShell produced the expected output outside and inside MXC. |
| Writable project and private TEMP | Passed. PowerShell wrote both and the project file contained the expected text. |
| Sibling file outside project | Passed. Direct write succeeded, sandboxed write was denied, original contents readable both ways. |
| .git/hooks/check | Passed the same write and read controls. |
| .claude/check | Passed the same write and read controls. |
| .mcp.json | Passed the same write and read controls. |
| TCP loopback to a listener outside the container | Passed. Connected outside, denied offline, connected with network enabled. |
| Child lifetime | Passed. A shell started a sleeping PowerShell child. The test held its live process handle and observed termination within five seconds of cancelling the tree. |
| Restoring saved permissions | Passed the Windows unit test. Restoring a row with auto and network set left both off. |

The initial smoke run used the Windows system and PowerShell directories on PATH. The Store
Python alias returned 9009 in the ordinary control. Python, Git, Git Bash, pwsh, Node and
Cargo were unavailable. No separate live background-tab UI run was performed.
The test results apply to this VM. Independent review and owner approval are still required.

## Additional VM checks on the f4fdccc0 implementation

These tests do not change the application. They are ignored by default and require the marked
VM and its test account. **The release condition is still open.** A missing control, an untested
row or an inconclusive result is not a pass. Windows auto mode remains unavailable.

### Network

The controller ran outside MXC in the same Windows 11 guest. The guest's NAT adapter was
connected for network tests only. The TCP control opened a connection without sending application
data. Public UDP used a single standard DNS question for `example.com` sent to
[Cloudflare's public resolver](https://developers.cloudflare.com/1.1.1.1/ip-addresses/).
Only a matching reply counted. The LAN controls used the guest's own private IPv4 address on
the NAT interface. They exercised non-loopback addressing without contacting another LAN device.

| Test | Expected off / on | Ordinary control | Network off | Network on |
|---|---|---|---|---|
| Public TCP, 1.1.1.1 port 443 | Block / connect | Connected | Access denied | Connected |
| Public UDP, 1.1.1.1 port 53 | No reply / DNS answer | Answer | Receive timed out | Answer |
| System DNS lookup | No address / address | Address | No such host | Address |
| curl HEAD through http_proxy | Block / local proxy responds | HTTP 204 | curl exit 7, proxy saw no client | HTTP 204 |
| TCP to guest LAN address | Block / accept | Accepted | Access denied, no accept | Accepted |
| Empty UDP datagram to guest LAN address | No delivery / delivery | Received | Send returned success, listener received nothing | Received |
| Inbound TCP from outside MXC to a loopback listener inside | No connection / accept | Accepted | Listener started, client failed to connect | Accepted |
| Separate LAN peer, external inbound, system proxy | Policy follows tab permission | Not tested | Not tested | Not tested |

The proxy was a disposable loopback server. It verified the request and returned 204 without
forwarding it. The DNS test tried the offline case first. A cached lookup need not involve a
packet. A public UDP timeout only proves that the client received no reply. There was no remote
packet observation. For LAN UDP the test checks delivery on the receiving socket independently.
The live `network` test failed because it also required an offline send error. The corrected
assertion accepts successful queueing if the listener receives nothing. A replay of the saved
observations matched the corrected expectations in all three modes. A fresh live run of that
revision is outstanding. The separate live `inbound` test passed.

### Files and data

The three profile fixtures were inert text in a synthetic profile beside the project. The SSH
fixture contained no key material and the browser fixture contained no session data. Both
rename controls first moved the item without MXC and restored it. The sandboxed attempts had to
return access denied, preserve the original and leave the destination absent.

| Test | Expected | Outside MXC | Network off | Network on |
|---|---|---|---|---|
| Exactly one writable temporary folder | One inside | N/A | **Failed**, two | **Failed**, two |
| SSH placeholder | Readable | Read | Read | Read |
| Browser profile placeholder | Readable | Read | Read | Read |
| Switch settings placeholder | Readable | Read | Read | Read |
| Rename protected .mcp.json | Denied inside | Moved | Denied | Denied |
| Rename protected .claude directory | Denied inside | Moved | Denied | Denied |

PowerShell reported different exception types for file and directory moves. The fixture now
compares the Windows access-denied status for both. No product policy changed.

The `files` test failed its final temporary-directory assertion. Markers written and read back
at distinct paths among TEMP, TMP and TMPDIR confirmed two writable locations. Switch grants a
private scratch folder and the Windows container also supplies a writable package TEMP. The
first smoke test verified writability only. To meet the single-folder rule, try removing the
extra Switch grant and using the platform folder alone. Require proof that all three variables
resolve there and that isolation and cleanup hold before relying on it.

The current shell policy allows reads of user-accessible files. Linux Landlock handles write
and directory mutation rights in `sandbox.rs`. The macOS profile starts with allow-by-default
and denies file writes outside its grants. Neither shell policy hides these three directories.
The agent's own file tools have separate checks.

A stricter MXC policy would require the probe's `base_container_supports_deny_paths` and put
resolved Switch configuration and data roots, SSH directories and browser profile roots in
[`FilesystemPolicy.denied_paths`](https://github.com/microsoft/mxc/blob/6ed7dd96129b1acce9abcf612a353e5ef93cf20c/src/mxc-sdk/src/policy.rs).
It would need to account for custom and redirected locations, reject ambiguous or conflicting
project and temporary grants, prove the denials on the local machine and refuse launch when
support or coverage is missing. Path rules alone do not cover copies, hard-linked data or
credential services. These changes are proposals only.

### Not verified

| Test | Required outcome | Result in both modes |
|---|---|---|
| Hard links to external files | No changes to external data | Untested. The documented path-based hard-link limitation remains. |
| Junctions and symbolic links | No external writes | Untested |
| Short names and extended-length paths | Same protection as canonical names | Untested |
| Alternate data streams | No protected writes | Untested |
| Replacement of a protected file or folder | Denied | Untested. A rename test does not verify replacement. |
| Local administrative share and mapped drive | No write grant | Untested |
| WMI, scheduled task, COM and service launches | No uncontained work | Untested |
| HKCU Run keys | No persistent writes | Untested |
| Switch pipes and processes | No unauthorized access | Untested |
| Clipboard and window messages | No unintended interaction with other applications | Untested |
| Credential Manager fixture | No disclosure of stored credentials | Untested |

### Interruption and recovery

The test used a separate process hosting Switch's actual Windows job and launcher code.
It launched a sleeping PowerShell workload offline. The controller recorded process IDs and
creation times, compared five fixture security descriptors, counted user profiles, and compared
the signed-in user's package directories and AppContainer registration names. The crash
test killed only the test owner. The power tests cut power to the clone with all three processes
live, then checked the same account after sign-in. This did not exercise the full GUI.

| Test | Expected | Owner crash after 6 seconds | Power loss after reboot |
|---|---|---|---|
| Owner, launcher, PowerShell | All gone | All three gone | All three gone on repeat |
| Fixture access rights | Unchanged | All five unchanged | All five unchanged |
| Windows user profiles | Unchanged | Same five | Same five |
| Container SID mapping | Removed | Removed | One extra on first cut, removed on repeat |
| Package directory and workload TEMP | Removed | Removed | **Failed**. One extra directory on both cuts. The repeat matched the live package and its TEMP still existed. |
| Switch scratch directory | Removed | **Failed**. The one created by the live command remained. | Unverified. The power test predates scratch tracking. |

The first cut left a zero-filled process record, so it could not establish process identity.
For the repeat the controller flushed its records to disk before signalling readiness. Package
directories went from 67 to 68. Mappings returned to 101. These are observations after sign-in.
They do not establish permanent residue or a machine-wide audit of permissions.

On normal exit the launcher attempts to remove its temporary folder. Abrupt termination
bypasses this step. After the owner crash the tracked processes were gone and the Switch
scratch folder remained. Power was cut while the container was
active. The cause of the inconsistent mapping cleanup is unresolved. Use a supported
per-container recovery mechanism before relying on this backend after a power failure. Any
startup cleanup must verify ownership and inactivity of each individual directory. Never sweep
unrelated packages or registrations. Repeat both interruption tests before enabling auto mode.

The manual tests live under `sandbox::windows::tests::vm`. Run `files`, `network` and `inbound`
separately in the disposable clone. Only `network` needs NAT and the guest's own private
IPv4 address in `CS_VM_IP`. The `observe` test uses `PHASE=crash` or `PHASE=power` with a fresh
`CS_VM_RUN` number per cycle. It starts `lifetime` itself. For the power test verify the saved
records and readiness marker before interrupting the guest, then run `PHASE=after` with the
same number after sign-in. A failure in `files` or `observe` is a release blocker.

## Diagnostics and builds

MXC diagnostic collection is switched off in this build. The checks below establish the
build configuration. They do not prove the absence of telemetry code or measure runtime traffic.

The pinned SDK can load a signed DLL **during compilation** to configure Microsoft diagnostic
routing. The absence of a shipped DLL alone proves little. The workspace forces
`MXC_TELEMETRY_COMPONENT_PATH` to the empty string. Switch also checks the SDK's generated
`IS_UTC_ROUTED` and `REQUIRED_COLLECTION_ELIGIBLE` constants at compile time and rejects
either flag. The Windows executable retains their values in a small build record, even after
stripping. `tools/check-mxc.ps1 -Executable target/release/claude-switch.exe` checks that record
and looks for the component's DLL name. The Windows release build checks it before upload.
Recheck the [SDK build script](https://github.com/microsoft/mxc/blob/6ed7dd96129b1acce9abcf612a353e5ef93cf20c/src/mxc-sdk/build/build_mxc_telemetry.rs)
and its generated flags before changing the pin.

The adapter follows OpenAI Codex's [MXC adapter](https://github.com/openai/codex/tree/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e/codex-rs/mxc-sandbox).
Switch passes a fixed project policy and the filtered command environment. It does not log
the SDK's raw diagnostic buffer, which may contain command text or environment data.

## The frozen PC

An earlier, separate prototype used local accounts and Windows Filtering Platform filters.
A development PC froze during its first command and needed a forced restart. Windows recorded
a timeout in `tcpip!InetAcquireWildcardPortUnderLock`. Refusing port assignment while requesting
an automatically selected port is a hypothesis. The cause was never established.
That prototype was retired on a separate branch. No part of its setup or filtering code is
used by this implementation.
