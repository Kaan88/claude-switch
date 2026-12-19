# Windows auto mode

Windows auto mode is **off pending owner approval**. The switch is
`WINDOWS_AUTO_MODE_APPROVED` in `crates/agent/src/sandbox/windows.rs`. The tab menu shows why
the option is unavailable. Outside auto mode, normal prompts and saved command rules still apply.

## Requirements

The native agent uses Microsoft's [MXC SDK](https://github.com/microsoft/mxc) 1.3.0 and only
its Windows ProcessContainer backend. It creates no local accounts and installs no service,
firewall rule or filter. There is no setup step or elevation request.

Microsoft lists Windows 11 builds 26100.9278, 26200.9278, 26300.9550 and 28000.2804 as the
first supported builds on their respective [servicing branches](https://github.com/microsoft/mxc/blob/main/docs/backends/process-container/os-version-support.md).
The runtime probe decides. A version number alone cannot confirm that the process security
environment (PSEC) is enabled. Switch requires the native API, the base-container tier, and
no access-list changes. Missing capabilities, an invalid request or a failed launch stop
the command. There is no retry in an ordinary shell or another backend.

## What a command can do

| Resource | Requested policy and limits |
|---|---|
| Project | The resolved tab folder is writable. Switch grants read-only access to its top-level `.git` (including hooks and config), `.claude` and `.mcp.json`. Git commands that update the index or references may fail. A drive root cannot be the project. |
| Temporary files | Each launcher creates a fresh directory and sets TEMP, TMP and TMPDIR to it. The user's whole temporary directory gets no write grant. Normal exit attempts cleanup. Killing the launcher can leave its temporary directory behind. |
| Other paths | Fixed local drive roots are read-only, subject to the user's existing permissions. This can include private files in the user profile. Removable volumes, mapped network drives and UNC shares get no implicit grants. Switch requires a local fixed drive for both project and temporary storage. |
| Links | Windows applies policy to resolved directory aliases. Hard links have separate path permissions. A writable name can change contents also visible through a read-only name. The boundary is on paths, so do not use auto mode in a tree with hard links to protected data. |
| Network | The tab switch controls outbound, inbound and host loopback access together. Offline requests deny all three. Online requests allow all three, including local services, subject to Windows support. There is no proxy exception. |
| Processes | Foreground and background shells share the same launcher. MXC starts the child suspended, assigns a kill-on-close job and then resumes it. The launcher waits with the policy alive. Remaining descendants end with the command, including when the launcher is killed. A detached server cannot outlive the shell. |
| Desktop | PowerShell needs desktop and Win32k access. The policy retains clipboard and input-injection restrictions. It requests registry read access. |

The permissions above describe the SDK request. A successful availability probe is no proof of
enforcement. The disposable-machine test compares ordinary and sandboxed commands and reports a
skip if the machine lacks the backend. It must be run separately from the normal workspace tests.

## Diagnostics and builds

The pinned SDK can load a signed DLL **during compilation** to configure Microsoft diagnostic
routing. The absence of a shipped DLL alone proves little. The workspace forces
`MXC_TELEMETRY_COMPONENT_PATH` to the empty string. Switch also checks the SDK's generated
`IS_UTC_ROUTED` and `REQUIRED_COLLECTION_ELIGIBLE` constants at compile time and rejects
either flag. The Windows executable retains their values in a small build record, even after
stripping. `tools/check-mxc.ps1 -Executable target/release/claude-switch.exe` checks that record
and checks for a reference to the component. Windows CI and packaging run it before upload.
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
